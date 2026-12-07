# Konae

Konae lets a person who does not write code, and a person who does, make the same small app and take it to another machine with its accounts, its data and its rules unchanged.

A Konae app is a small web app for a group: a sign-up sheet, a room booking, a stock list, a members' area. Each app has its own pages, its own SQLite database, its own accounts and its own address. You describe the app to a build agent in the editor, or write its files in a folder with the `konae` CLI. Either way the app is one folder: its pages, `schema.sql`, the Server Actions in `actions.json`, its database and its app accounts. The editor checks the app before it publishes, and the server that runs it checks again and refuses the same mistakes with the same words. So an app the editor accepts still runs on the machine it moves to.

## Words you need first

| Word | What it is |
| --- | --- |
| Editor | The web page where an owner makes and manages apps. Its build agent turns plain words into the app's files, with a model key the owner brings. |
| CLI | The `konae` command. It creates an app folder, runs it on your computer and publishes it. |
| Kernel | The server that runs apps. It serves the pages, answers the Server Actions and keeps each app's accounts and data. It runs inside Konae, or alone as the `kernel` binary. |
| Installation | One running Konae: the editor, its Kernel and the data of its apps. konae.es runs one, and you can run your own. |
| Owner | A person with a Konae account on an installation. An owner makes, publishes and exports apps. |
| App user | A person with an account in one app. The account lives in the app's folder, so it moves with the app. An app folder carries no owner. |

## Try it, use it or host it

| To | Do this | You need |
| --- | --- | --- |
| Try an app on your computer | [Make a first app from a folder](#make-a-first-app-from-a-folder) with `konae init` and `konae dev` | The CLI from a release. No account, Bun or Rust. |
| Make apps on konae.es | [Request an invitation](https://konae.app/p/invitation/), create your owner account with its code, then [make a first app in the editor](#make-a-first-app-in-the-editor) at `https://app.konae.es` | An invitation code and a model key |
| Run your own installation | [Run it in Docker](#run-it-in-docker) | Docker |
| Work on Konae itself | [Run it from a checkout](#run-it-locally) | Bun and Rust |

## Where the data and the permissions come from

The app's files state its data and its rules, and the Kernel enforces them.

- `app/schema.sql` declares the tables. At publish the Kernel changes the app's own SQLite database to match, and asks before a change deletes a table or a column.
- `app/actions.json` names every read and write as a Server Action: one SQL statement and who may call it. `anonymous` lets a signed-out visitor call it, and `authenticated` needs an app account. A page calls an action by name and never sends SQL.
- `konae.json` says who may open the app, `public` or private, and who may create an app account, its Signup Policy: Open, Allowlist, Invitation only or Closed.

An app that needs administrators keeps a role column in its own table and checks it in the action's SQL. [Accounts and access](./docs/accounts-and-access.md) has the details.

## How it fits together

Konae is the platform: the editor, the build agent, owner accounts, the owner's MCP on `/mcp` and the project list. The editor, the CLI and outside agents all publish through that MCP. The Kernel runs the apps. Owners exist only in Konae. App users exist only in their app's folder, so an exported app carries its accounts and leaves its owner behind.

```mermaid
flowchart TB
  NC["A person who does not write code<br/>describes the app"]
  CO["A person who writes code<br/>edits the app's files"]
  subgraph konae["Konae, the platform"]
    ED["Editor and build agent"]
    GATE{{"Validation Gate"}}
    CLI["konae CLI on a folder"]
    MCP["Owner's MCP on /mcp"]
  end
  subgraph kernel["Kernel, the server that runs apps"]
    CHECK{{"The same checks,<br/>refused with the same words"}}
    APP[("App folder<br/>konae.json, app/, dist/, data/")]
  end
  NC --> ED --> GATE --> MCP
  CO --> CLI --> MCP
  MCP --> CHECK --> APP
  APP -->|"pages and Server Actions"| USERS["Visitors and app users"]
  APP -->|"export"| ELSE["Another machine<br/>the kernel binary alone, or another Konae"]
```

The Validation Gate is the editor's check. It runs before **Apply**, and the Kernel runs the same rules at publish and when it opens a folder elsewhere.

## Make a first app from a folder

`konae init` and `konae dev` need no account and no installation. Download the CLI for your platform, `darwin-arm64`, `darwin-x64`, `linux-x64` or `linux-arm64`, from the [latest release](https://github.com/danibram/konae/releases), check it and put it on PATH:

```sh
v=0.18.0
base=https://github.com/danibram/konae/releases/download/v$v
curl -fLO "$base/konae-$v-darwin-arm64"
curl -fLO "$base/SHA256SUMS"
shasum -a 256 -c --ignore-missing SHA256SUMS
chmod +x "konae-$v-darwin-arm64"
mv "konae-$v-darwin-arm64" /usr/local/bin/konae
```

On Linux, `sha256sum -c --ignore-missing SHA256SUMS` does the check. Any directory on PATH works, and `/usr/local/bin` may need `sudo`. The binary is not signed, so on macOS a file saved from a browser needs `xattr -d com.apple.quarantine <file>`. `curl` does not set that flag. The macOS arm64 CLI requires macOS 13.0. From a checkout of this repository, write `bun run konae --` instead of `konae`.

```sh
konae init --dir /tmp/my-list --name "My list" --template tasks
konae dev --dir /tmp/my-list
```

`init` writes the app settings, template sources and developer files. `dev` builds the pages into `dist/`, downloads the Kernel that matches the CLI and checks it against the release's `SHA256SUMS`, and runs it on the folder with the folder's own `data/`. It prints the app's address, `http://my-list.localhost:8796`. Edits to the files in `app/` rebuild and restart it. `KONAE_KERNEL_BIN` names a local Kernel instead.

The `tasks` template is a public list that anyone with the link can use. Without `--template`, `init` writes `notes`, which is private and takes accounts by invitation only. [Build recipes](./docs/cli.md#build) covers apps that import npm packages or declare their own build.

To publish, `login` saves a credential and the installation's address in the folder's `.konae/`, and the first `publish` registers the project there and prints its address. `--url` is the editor's address. `login --browser` signs in through the browser, so no password passes through the terminal:

```sh
konae login --browser --dir /tmp/my-list --url https://app.konae.es --manage-users --export-data
konae publish --dir /tmp/my-list
```

A token cannot widen itself, so ask for `--manage-users` and `--export-data` now, because `pull`, `export --with-data` and inviting app users need them. Without `--browser`, `login` reads `KONAE_EMAIL` and `KONAE_PASSWORD`. With no owner account on that installation yet, `KONAE_SETUP_KEY` creates the first owner and `KONAE_INVITATION_CODE` a later one.

A folder-published app opens in the same editor as an editor-created app, with the same `app/` files. `hostname --set <name>` moves the app to another generated name, and `secret set <name>` reads a secret's value from stdin, so it stays out of argv.

To debug against what the published app holds, `pull --data-only` downloads a snapshot of the published data, `dev --reset` loads it after a backup, and `rehearse` checks your source change against it. `publish` never sends local rows. `push --yes` is a separate command that replaces the published data with the local `data/` after a backup, and it never merges rows. [Rehearse a source change locally](./docs/guides/rehearse-locally.md) gives the full path, and [schema transformations](./docs/guides/schema-transformations.md) covers renames and backfills.

[Edit files with the CLI](./docs/guides/edit-files-with-the-cli.md) explains each step, and [the CLI reference](./docs/cli.md) covers `pull`, `sql`, `events`, `contract` and `conform`.

A page imports the SDK from the static build artifact:

```js
const session = await miniapp.auth.session();
const rows = await miniapp.actions.call("tasks.list");
await miniapp.actions.call("tasks.create", { title: "Ship it" });
const files = await miniapp.files.list();
```

## Make a first app in the editor

Open the editor of an installation and sign in as an owner. Press **New project**, write what the app should do or pick a template. Press **Connect a model** to give the build agent your Anthropic, OpenAI or OpenRouter key, which stays in this browser. The provider account pays for the model calls; the installation does not proxy them or supply a key. Describe a change. Its proposal appears in Preview with test rows before **Apply** keeps it. **Deploy** publishes the app and shows its address. [First app from the editor](./docs/guides/first-app-from-the-editor.md) walks through it.

## Take the app to another machine

Export carries the app folder with its accounts, data and rules. The editor downloads a tar from **More** > **Export**. From a folder:

```sh
konae export --dir /tmp/my-list --out /tmp/my-list-export --with-data
```

`konae dev` serves the exported folder in place, with its data, at its own address:

```sh
konae dev --dir /tmp/my-list-export
```

The `kernel` binary also serves a directory of app folders with no Konae around it. Put the folder at `apps/<id>/` of a data directory, where `<id>` is the `id` in its `konae.json`, and start the binary. [Get the binary](./docs/guides/take-the-app-elsewhere.md#get-the-binary) shows the download. From a checkout:

```sh
cargo build --manifest-path kernel-rs/Cargo.toml --bin kernel
mkdir -p /tmp/kernel-data/apps
cp -R /tmp/my-list-export "/tmp/kernel-data/apps/$(bun -e 'console.log(require("/tmp/my-list-export/konae.json").id)')"
KONAE_DATA_DIR=/tmp/kernel-data KONAE_PUBLIC_ORIGIN=http://localhost:8787 kernel-rs/target/debug/kernel
```

Either way the Kernel checks the folder as Konae checks a release, prints `Serving My list at http://my-list.localhost:...`, and serves the app with its rows. App users sign in with the passwords they already have. The exported folder's `.env.example` names the Kernel image, so `cp .env.example .env` and `docker compose up -d` run the same binary in a container. The folder's `AGENTS.md` lists the `kernel` commands that manage users, keys and secrets. [Take the app elsewhere](./docs/guides/take-the-app-elsewhere.md) covers both, and the import into another Konae. Google sign-in and the secrets of connected services stay behind, so the owner sets them again there.

## Run it in Docker

The published image carries Konae, its Kernel and the editor, so a machine with Docker needs no Bun, Rust or checkout. Replace `your-setup-key` with a long random key of your own before running this command. You will use it to create the first owner.

```sh
docker run -d --name konae -p 127.0.0.1:8787:8787 -v konae-data:/data \
  -e KONAE_SETUP_KEY='your-setup-key' -e KONAE_PUBLIC_ORIGIN=http://localhost:8787 \
  ghcr.io/danibram/konae:latest
```

Open [http://localhost:8787](http://localhost:8787), press **Create owner account** and give that key. Pin a version tag, such as `0.18.0`, on a server you keep running. The data stays in the `konae-data` volume. The image is built for `linux/amd64` and `linux/arm64`. Without `KONAE_MAIL_TRANSPORT` the container sends no email, so invitations to app users are refused; `KONAE_MAIL_TRANSPORT=development` writes them to `mailbox.jsonl` in the volume instead. Before another machine can reach it, set the domain, a proxy with TLS and email as [Operate an installation](./docs/operate.md#before-a-kernel-is-reachable) describes.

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

`dev:local` compiles and starts Konae, with its Kernel, on port `8790` and the editor on port `4173`. `KONAE_KERNEL_PORT` and `KONAE_EDITOR_PORT` change the ports. Open [http://localhost:4173](http://localhost:4173). The editor signs you in as `dev@konae.local` and opens Projects. An existing owner session stays signed in. The development owner's generated credentials stay in `data/kernel-local/.env.dev-owner`, which Vite refuses to serve. Automatic sign-in requires the editor and Kernel on loopback. Run `KONAE_DEV_AUTO_LOGIN=0 bun run dev:local` to test signup and manual sign-in instead. On this fresh install the setup key is `local-development-key`, so `KONAE_SETUP_KEY=local-development-key konae login --dir <folder> --url http://localhost:4173` creates an owner from the CLI.

Local data stays under `data/kernel-local`, and `KONAE_DATA_DIR` moves it. Nothing sends real email locally. Account links and invitations land in `data/kernel-local/mailbox.jsonl`, and an app invitation also hands its link to the owner who sent it.

The [Rust workspace](./kernel-rs/Cargo.toml) disables debug information in development and test builds. This reduces the disk space used by debug artifacts on macOS.

`scripts/dev-compose.sh up --build` builds both function runners and the Wasm preparer, then starts the stack with a gateway and S3 store at [http://app.localhost:8080](http://app.localhost:8080). Plain `docker compose up` refuses to start without the runner hashes that script sets. [Operate an installation](./docs/operate.md) covers the stack, environment variables, copies, restores, and email.

## Documentation

Open **Usage** from a published app's project menu to see daily Function calls and successful Server Actions by name. [Usage and Signals](./docs/reference/usage-and-signals.md) describes what the Kernel counts.

The documentation is markdown under [`docs/`](./docs/README.md). The docs site is itself a Konae app, [`examples/site`](./examples/site/README.md), which publishes those files under `/docs/` beside the home.

| To | Read |
| --- | --- |
| Learn the words | [Concepts](./docs/concepts.md) |
| Write an app | [The Capsule](./docs/capsule.md), [Server Actions](./docs/server-actions.md), [Server functions](./docs/functions.md), [the SDK](./docs/sdk.md) |
| Decide who gets in | [Accounts and access](./docs/accounts-and-access.md) |
| Do one task | The guides in [`docs/guides/`](./docs/guides/) |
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
bun test --timeout 30000
bun run test:e2e:local
# Needs the Docker stack
bun run test:e2e:minio
```

Some integration tests copy to an S3 store. They read `KONAE_TEST_S3_ENDPOINT`, `http://127.0.0.1:9000` by default, with the `konae` credentials and the `konae` bucket that `docker compose up minio minio-init` creates.

## Status

Konae runs as a self-hosted installation. A version tag publishes `ghcr.io/danibram/konae` and `ghcr.io/danibram/konae-kernel`. [Releasing](./docs/releasing.md) is the cut process, and [CHANGELOG.md](./CHANGELOG.md) lists what each release holds. These are still missing:

- A production recipe. The repository ships a local stack, and [Operate an installation](./docs/operate.md#before-a-kernel-is-reachable) lists what an operator sets, but TLS and the proxy are the operator's own.
- Teams. A project has one owner.
- App release history. A publish replaces the app's built files, with no rollback.
- Quotas shown to owners, alerts and account closing.
- `"access": "granted"` on an action. Both doors refuse it until the Kernel supports deployment grants.

The S3 file store is tested against RustFS only.

## License

Konae is released under the MIT License. See [LICENSE](./LICENSE).

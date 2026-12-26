# Take the app elsewhere

Export the app folder to move one app's accounts, data and rules to another machine.

## Pick the right move

| You want | Use | Why |
| --- | --- | --- |
| A copy of one app on another machine | Export and import of the app folder | It moves one Deployment's settings, sources, built files, database, accounts, files and, when present, Usage and Signals. |
| To move a whole installation | Copy | It moves every app and the installation's owner accounts. The operator restores it. |

```mermaid
flowchart TB
  A["One app"] -->|Export with data| F["App folder"]
  F -->|Run| K["Standalone<br/>Kernel"]
  F -->|Import| O["Another Konae<br/>installation"]
```

Export one app to run it on a standalone Kernel or import it into another Konae installation. To move every app and the owner accounts together, ask the operator to [restore an installation copy](../operate.md#data-directory-and-copies).

An export never moves sessions, email links, live API keys or signing secrets. People sign in again on the destination. For a passkey, check the [sign-in hostname](../reference/export-and-import.md#moving-passkeys) before the move. Each API key arrives revoked, so you issue new ones. You set each secret again on the destination.

## In the editor

Open **Settings > Move the app**. **Export** downloads the app folder as a `.tar` file. On the other installation, create a project, deploy it once, open the same section and choose the file under **Import**. A draft has no accounts or data to export and cannot import.

An import keeps the destination's addresses, secrets, API keys and Signup Policy. It replaces the rows, accounts and files when you import data, and the pages and rules when you import sources. When you import data, pending invitations and enrollment links stop working, so send them again.

## Before you start

- **The app's folder.** Its `konae.json` holds the `id` of the published app. The examples use `/tmp/my-app`.
- **An empty folder.** The export writes into it. The examples use `/tmp/my-app-export`.
- **The CLI.** [Install `konae` for your computer](./edit-files-with-the-cli.md#before-you-start).

## Steps

1. **Log in with `export_data`.** Skip this when the login saved in the folder already has it. `tool session_inspect` shows it in the `can` map. Replace the example URL with your editor's address.

    ```sh
    konae login --browser --dir /tmp/my-app --url http://localhost:8787 --export-data
    ```

2. **Export the folder with its data.** For a live move, verify the expected rows from Intake Functions before the final export. The export carries accepted messages and files but pauses pending Function attempts. [Pending work at cutover](../reference/export-and-import.md). This writes the folder, with the published app's data, into an empty folder.

    ```sh
    konae export --dir /tmp/my-app --out /tmp/my-app-export --with-data
    ```

3. **Verify the published app.** Start Compose or the standalone Kernel on the exported artifacts as described in [Run it without Konae](#run-it-without-konae). Open a published page or call a published Function and check its result. To test draft edits, make a separate copy for `konae dev`, which rebuilds from `app/`. To move into another Konae installation, follow [Import on the destination](#import-on-the-destination).
4. **Set each signing secret and issue new API keys.** Secrets never travel, and each API key arrives revoked.

## Check it worked

- On the destination, sign in with an existing app account. Check that you can open a row and a private file that belong to that account.
- After `project_export`, the read-back is `transfer_read`. Verify the size and SHA-256 of every download.
- After `transfer_begin` or `transfer_complete`, the read-back is `transfer_status`. `transfer_write` answers `nextOffset`, the start of the next block, so it needs none. Bytes in an open transfer are not a Deployment.
- After `release_apply` on the destination, read its receipt with `release_read` using the destination `projectId` and the same `planId`.

## What the folder holds

```text
my-app/
  konae.json      name, visibility, Signup Policy, sign-in methods, contact email, Kernel version
  app/            the sources: pages, actions.json, schema.sql
  dist/           the built files the Kernel serves
  data/           database.sqlite, identity.sqlite, usage.sqlite, files/
  AGENTS.md       what a coding agent needs to work on the folder
  action-contract.md, actions.d.ts
  compose.yaml, .env.example
  package.json, scripts/    npm run build writes dist/ from app/
```

`data/` holds password hashes and uploaded files, so keep an export with data private. The folder's `.gitignore` keeps `data/` and `.env` out of Git.

## Other ways to export

**The login.** Only an OAuth client on this machine, such as `login --browser --export-data`, gets `export_data`. Otherwise use a password login, or a token the owner creates in their browser session with that permission.

**Without data.** `export` without `--with-data` writes the folder without `data/` and needs no credential.

**The editor.** Choose Export. A published app downloads as a tar of the folder with its data. An app not published yet downloads its sources and build. When `app/actions.json` differs from the actions the published app runs, the editor says that `app/` is ahead of `dist/` and `data/`.

**MCP.** Call `project_export { projectId }`. It returns `folder`, a download of `konae.json`, `app/` and `dist/`, and a manifest with one download per part of `data/`. The parts are `database`, `identity`, `files` and, when the app recorded any, `usage`. Read each download with `transfer_read` and its `transferId` and `offset` until `nextOffset` equals `size`. Check its SHA-256, then call `transfer_cancel`.

`sourcesAhead` compares `app/` with the release's `sourceDigest`. Older releases without a digest compare `app/actions.json` with the actions the release runs.

The editor's Export and `konae export` also include generated developer files. The `project_export` MCP transfer carries `konae.json`, `app/` and `dist/`, and each data component is a separate download.

## Run it without Konae

The `kernel` binary serves an exported folder as it is, with its `data/`. It writes its own record into `.konae/` and prints the app's address. Existing passwords still work for apps that offer password sign-in.

The export holds two states of the app. `konae.json` and `app/` carry saved drafts. A separate released snapshot keeps the effective published settings, actions, schema and artifact identity.

- When `dist/` is unchanged, a new Kernel keeps that applied state, even when the saved settings or sources are ahead.
- When the artifact changes, startup reads the current sources and applies their matching settings, actions and schema through the normal confirmation path.
- Legacy folders recover applied state from the Installation record and live database, and do not treat `app/` drafts as released.

### Get the binary

Find the Kernel binary and `SHA256SUMS` in the [release for the version in the exported folder's `konae.json`](https://github.com/danibram/konae/releases). Replace `X.Y.Z` with that version. Use `darwin-arm64`, `darwin-x64`, `linux-x64`, or `linux-arm64` for your platform.

```sh
base=https://github.com/danibram/konae/releases/download/vX.Y.Z
curl -fLO "$base/kernel-X.Y.Z-darwin-arm64"
curl -fLO "$base/SHA256SUMS"
shasum -a 256 -c --ignore-missing SHA256SUMS
chmod +x kernel-X.Y.Z-darwin-arm64
```

- On Linux, `sha256sum -c --ignore-missing SHA256SUMS` does the check.
- The binary is not signed, so a file saved from a browser may need `xattr -d com.apple.quarantine <file>` on macOS.
- The Linux binaries need glibc 2.36 or newer.
- The 0.6.0 release attached no binaries, so build from a checkout for that version.

To build it from a Konae checkout instead, which needs a Rust toolchain:

```sh
cargo build --manifest-path kernel-rs/Cargo.toml --bin kernel
```

That writes `kernel-rs/target/debug/kernel`.

### On this machine

To try the saved draft, use a separate copy. `dev` rebuilds from `app/` and restarts the Kernel when those files change. The compiled CLI downloads the matching Kernel binary and verifies its checksum. Set `KONAE_KERNEL_BIN` to a local binary to use it instead. From a repository checkout without that variable, `dev` builds the Kernel with Cargo.

```sh
draft=$(mktemp -d)
cp -R /tmp/my-app-export/. "$draft/"
KONAE_KERNEL_BIN="$PWD/kernel-X.Y.Z-darwin-arm64" konae dev --dir "$draft"
```

To serve app folders with the standalone Kernel, put each folder under `apps/` in its data directory. Name the folder with the `id` from its `konae.json`. Replace `app_example` with that ID, then start the Kernel.

```sh
app_id=app_example
mkdir -p /tmp/kernel-data/apps
cp -R /tmp/my-app-export "/tmp/kernel-data/apps/$app_id"
KONAE_DATA_DIR=/tmp/kernel-data KONAE_PUBLIC_ORIGIN=http://localhost:8787 ./kernel-X.Y.Z-darwin-arm64
```

With the cargo build, the last line starts `kernel-rs/target/debug/kernel` instead.

It prints `Serving <name> at http://<slug>.localhost:8787` and `Kernel listening on 8787`. `KONAE_KERNEL_PORT` changes the port.

### In a container

1. **Copy the example settings.** Run this in the exported folder.

    ```sh
    cp .env.example .env
    ```

    The export fills `KONAE_KERNEL_IMAGE` with `ghcr.io/danibram/konae-kernel:<the version in konae.json>`. Add a mail transport if the app sends invitations or password resets. The Kernel seals queued email links with a key it writes to `mail-key` in its volume on the first start.

2. **Start it.** From the exported folder, start the Kernel and read the address it prints.

    ```sh
    docker compose up -d
    docker compose logs kernel
    ```

    With the example settings the app answers at `http://<slug>.localhost:8787`. `KONAE_PORT` and `KONAE_PUBLIC_ORIGIN` in `.env` change the port.

The Kernel runs as the person who owns the folder, so the files it writes into it stay theirs.

The Kernel refuses a folder whose routes sign with a secret it does not hold, because secrets never travel. Set each one, then restart:

```sh
docker compose stop kernel
printf '%s' "$SECRET" | docker compose run --rm --no-deps -T kernel secret set orders_hook
docker compose start kernel
```

**Functions in a container.** If the published app has functions, the export selects the packaged StarlingMonkey runner and preparer, sets the worker identity and keeps the prepared component cache under the installation volume. The entrypoint creates the cache and drops to the Kernel UID before startup. Compose uses Docker's default security profiles and adds only `SETUID`, `SETGID` and `KILL` for the Kernel. The Wasm worker policy does not need cgroup delegation. A function app's routes run through the runner in the matching Kernel image after `docker compose up -d`.

**A checkout's Kernel in a container.** Build the image from the Konae checkout, then set `KONAE_KERNEL_IMAGE=konae-kernel:local` in the exported folder's `.env`.

```sh
scripts/build-functions-runner.sh <amd64|arm64> .konae/functions-runner
docker buildx build --build-context functions-runner=.konae/functions-runner \
  --build-arg FUNCTIONS_RUNNER_SHA256="$(shasum -a 256 .konae/functions-runner/konae-functions-runner-wasm | awk '{print $1}')" \
  --build-arg FUNCTIONS_DENO_RUNNER_SHA256="$(shasum -a 256 .konae/functions-runner/konae-functions-runner-deno | awk '{print $1}')" \
  --build-arg FUNCTIONS_PREPARER_SHA256="$(shasum -a 256 .konae/functions-runner/konae-functions-prepare | awk '{print $1}')" \
  -f Dockerfile.kernel -t konae-kernel:local .
```

### Manage the app from the machine

Outside Konae, the `kernel` binary's commands do what Konae's editor does for app users, keys and secrets. Each one calls the function the editor's tool calls, refuses with the same words, and prints the answer as JSON. Stop the serving Kernel before running a command on its data directory.

Under Compose, stop the service with `docker compose stop kernel`, run the command, then restart it with `docker compose start kernel`. When running the binary directly, keep the same `KONAE_DATA_DIR`, such as `KONAE_DATA_DIR=/tmp/kernel-data kernel-rs/target/debug/kernel users`.

```sh
docker compose run --rm --no-deps kernel users
docker compose run --rm --no-deps kernel invite ana@example.com
docker compose run --rm --no-deps kernel suspend <user id>
docker compose run --rm --no-deps kernel resume <user id>
docker compose run --rm --no-deps kernel signup-policy invitation
docker compose run --rm --no-deps kernel api-key create billing --action orders.create
docker compose run --rm --no-deps kernel api-key revoke <key id>
docker compose run --rm --no-deps kernel sql "SELECT count(*) FROM orders LIMIT 1"
docker compose run --rm --no-deps kernel maintenance on
docker compose run --rm --no-deps kernel enter ana@example.com
```

`enter` labels the entry with the login name of whoever ran it when the shell sets `USER`, and `operator` otherwise. Inside a container that is usually `operator`, so note who ran it. A Kernel without Konae keeps no audit log, so the Kernel's log, `docker compose logs kernel`, records the entry when the link is used.

The exported `AGENTS.md` lists every command with its options. An export carries each API key revoked, so issue new ones with `kernel api-key create`.

## Serve the app on its own domain

An app on an installation can answer on a domain of its own. Give the Deployment a custom domain with `konae domain --dir /tmp/my-app --set notes.example.org` or `domain_set`, add the TXT record it prints, and run it again. The installation's operator routes the name to the Kernel and terminates TLS for it. [Give the app an address](./give-the-app-an-address.md#add-a-custom-domain) has the steps.

The page and its Server Actions answer from the same host. The SDK calls `/_konae/mcp` on the page's own host, and the Kernel refuses an `Origin` that is not the app's. You cannot serve the page from another host and call the Kernel across origins.

An export carries the custom hostname without its verification token, so the destination issues a new token and the name verifies again there.

## Import on the destination

**Into an app that already exists on another Konae.** In the editor, open **Settings > Move the app** and choose the exported tar under **Import**. It backs up what it replaces first, never merges rows, and keeps the app's Signup Policy, address, secrets, sessions and API keys. Over MCP, `project_import` does the same with `replace` set to `sources`, `data` or `both`. On a bare `kernel`, stop it and run `kernel import <folder>`.

**Into a new app over MCP.**

1. **Create the project and set its secrets.** Run `project_create` with the same `projectId`. Then set each signing secret the app uses before you publish. The value takes 16 to 512 characters. In the example, `DESTINATION_URL` is the destination editor's address and `DESTINATION_TOKEN` is a credential for that installation. Replace `app_...` with the project ID. The command reads the value in `SECRET` from standard input.

    ```sh
    printf '%s' "$SECRET" | KONAE_MCP_TOKEN="$DESTINATION_TOKEN" konae tool secret_set '{"projectId":"app_...","name":"orders_hook"}' --stdin value --url "$DESTINATION_URL"
    ```

2. **Upload each part of the data.** For each part the manifest lists, call `transfer_begin` with `size`, `sha256`, `projectId` and its name as `component`. Call `transfer_write` for each block, then `transfer_complete`.
3. **Release it.** Upload the release JSON built from `app/` and `dist/`, with `initialPackage` holding the `manifest` and a `components` map of part name to `transferId`. Then call `release_plan` and `release_apply`. An import installs only into a project that has no Deployment yet. The same data imported again returns the first import.
4. **Issue new API keys.** `api_keys_list` shows each key revoked at import.

## The same move on a laptop

`konae pull` and `konae dev --reset` are the same export and import for a laptop. `pull` exports the published app's data into `.konae/pull/data`. `dev --reset` imports it into the folder's `data/` with the `kernel` binary's `import` command, after a backup.

`konae push` goes the other way. It imports the folder's `data/` into the published app with `project_import`, after a backup. [Bring existing data](./bring-existing-data.md) shows it.

## Read next

- [Rehearse a source change locally](./rehearse-locally.md)
- [Bring existing data](./bring-existing-data.md)
- [Give the app an address](./give-the-app-an-address.md)
- [Export and import reference](../reference/export-and-import.md)
- [Operate an installation](../operate.md)

# Edit the app's files with the CLI

Create an app folder with `init`, run it on your machine with `dev`, then `login` and `publish` it to a Konae installation.

## Before you start

- **The CLI.** Download `konae` for your platform, `darwin-arm64`, `darwin-x64`, `linux-x64` or `linux-arm64`, from a [Konae release](https://github.com/danibram/konae/releases). It runs without Bun or Rust. Check it against the release's `SHA256SUMS` and put it on your PATH:

    ```sh
    v=0.18.0
    base=https://github.com/danibram/konae/releases/download/v$v
    curl -fLO "$base/konae-$v-darwin-arm64"
    curl -fLO "$base/SHA256SUMS"
    shasum -a 256 -c --ignore-missing SHA256SUMS
    chmod +x "konae-$v-darwin-arm64"
    mv "konae-$v-darwin-arm64" /usr/local/bin/konae
    ```

    On Linux, `sha256sum -c --ignore-missing SHA256SUMS` does the check. Any directory on PATH works, and `/usr/local/bin` may need `sudo`. The binary is not signed, so on macOS a file saved from a browser needs `xattr -d com.apple.quarantine <file>`. `curl` does not set that flag.
- **To publish, an installation and an owner account on it.** konae.es is one, by invitation, with its editor at `https://app.konae.es`. Your own is another. You need neither to create and run an app locally.

From a repository checkout, write `bun run konae --` instead of `konae`. `bun run scripts/build-konae-binary.ts` compiles the checkout's CLI to `out/konae-<version>-<os>-<arch>`.

## Steps

1. **Create the app folder.** `init` needs an empty folder and no account. `tasks` is a public template, so anyone with the link can use it.

    ```sh
    konae init --dir /tmp/my-app --name 'My app' --template tasks
    ```

2. **Run it locally.** `dev` builds the pages and runs the Kernel on the folder, with the folder's own data. It prints the app's address, `http://<slug>.localhost:8796` by default, and an events page on the next port.

    ```sh
    konae dev --dir /tmp/my-app
    ```

3. **Edit the files in `app/`.** `dev` rebuilds and restarts when a file changes, so reload the page after each change. Email never leaves your machine. `konae events --dir /tmp/my-app` lists it, along with calls, scheduled runs and Signals.
4. **Log in.** `--url` is the editor's address: `https://app.konae.es` on konae.es, `http://localhost:8787` for the README's `docker run`, `http://localhost:4173` under `bun run dev:local`. Ask for every permission you will need now, because a token cannot add permissions later.

    ```sh
    konae login --browser --dir /tmp/my-app --url https://app.konae.es --manage-users --export-data
    ```

    `--browser` signs you in through the browser, so no password passes through the terminal or an agent. Without it, `login` asks for your email and password in the terminal. With no owner account on that installation yet, set the setup key or an invitation code as [Login details](#more-on-each-step) shows.
5. **Publish.** This builds the folder and publishes it to the installation `login` saved. The first publish creates the project there. It prints the Deployment URL.

    ```sh
    konae publish --dir /tmp/my-app
    ```

6. **Open the Deployment URL** and use one feature that reads or writes a row.

The project now opens in the editor too, with the same `app/` files.

## Check it worked

The URL `publish` prints is not proof. Read the Deployment back through MCP, the same door the CLI wrote through.

- `release_read` reads the receipt of `release_apply` by project and plan ID. `project_inspect` reads back `project_create` and shows the live Deployment and its URL.
- Open the Deployment URL and call one Server Action. `actions_invoke` is its own read-back, so call a query to see a row you wrote.
- Decide what your credential may do from `session_inspect`'s `can` map, not from memory of which flags `login` took.

## Optional: check the Action Contract

`contract` writes the Action Contract. `conform` calls every action on a Deployment and checks its answers. It runs each mutation once, so point it at a test Deployment.

```sh
konae contract --dir /tmp/my-app
konae conform --url <app URL> --contract /tmp/my-app/action-contract.json
```

## More on each step

**What `init` writes.** The template goes into `app/`. Beside it go `konae.json`, `.gitignore`, `AGENTS.md`, `action-contract.md`, `actions.d.ts`, `compose.yaml`, `.env.example`, `package.json`, `tsconfig.json` and build scripts under `scripts/`. `build` creates `dist/`. `init` does not create `data/`.

**Templates.** The Signup Policy is Invitation only. The app is private unless its template is made for visitors, as `tasks`, `form` and `gallery` are. Without `--template`, `init` writes `notes`, which is private, so its first `dev` serves a sign-in page.

**The test account.** When the app has no account and its Signup Policy is not Open, `dev` tries to invite `test@example.com` and prints the invitation link. Open it to choose a password and sign in. Email, invitations and notices included, lands in `.konae/kernel/mail-testbox.jsonl`.

When `dev` prints `Could not invite the test account` instead, it also prints an `invite` command for the app's Kernel. Stop `dev`, run that command with your email, start `dev` again and open the link that lands in `mail-testbox.jsonl`.

`dev` uses the built-in compiler for standard apps. A declared `app/build.json` or a custom root package script selects the local npm build. Install the dependencies the build needs before starting it.

**Which Kernel `dev` runs.** From a repository checkout, `dev` uses that checkout's Kernel and builds it with Cargo if the binary is absent. The compiled CLI downloads the Kernel that matches its version and checks it against the release's `SHA256SUMS`. Set `KONAE_KERNEL_BIN` to use a local binary with either one. `dev` never talks to production.

**Login details.**

- `login` saves a 24-hour token with `read`, `write` and `publish`, and the installation's address, in `<folder>/.konae/credentials.json`. Keep `.konae` out of Git. `KONAE_MCP_TOKEN` overrides the file.
- Without `--manage-users` and `--export-data`, you need a second login before `pull`, `export --with-data`, turning on the `auth` module with `module_set`, or `app_invitations_create`.
- `login` reads `KONAE_EMAIL` and `KONAE_PASSWORD`. In a terminal it asks for either one that is unset and does not echo the password. A script has no terminal, so it sets both.
- To create the owner account in the same step, set `KONAE_SETUP_KEY` for the installation's first owner, or `KONAE_INVITATION_CODE`, the code the operator issued, for a later one. On a fresh local install the setup key is `local-development-key`. A reachable installation needs its operator's key.
- When the installation requires email verification, signup asks for the email first, and the verification page asks you to choose a password.

```sh
KONAE_EMAIL=you@example.com KONAE_PASSWORD=... KONAE_SETUP_KEY=local-development-key \
konae login --dir /tmp/my-app --url http://localhost:4173 --manage-users --export-data
```

**Publish details.** After a folder publish, the editor reads back the released files and records the revision it saw. A later publish is refused if the sources changed in between, including a save after release planning.

## Visibility and signup

`publish` deploys the app as private unless `konae.json` sets `visibility` to `"public"`. `signupPolicy` sets who may create an app account on the first release. A later publish that names another policy warns and changes nothing.

To change the policy or invite someone after that, call the owner tools below. They need `manage_users`, so log in with `--manage-users`. `projectId` is the `id` in `konae.json`. `mode` is `open`, `invitation`, `closed` or `allowlist`, and `allowlist` takes exact emails or `@domain` entries.

```sh
konae tool modules_read '{"projectId":"app_..."}' --dir /tmp/my-app
konae tool module_set '{"projectId":"app_...","module":"auth","options":{"signupPolicy":{"mode":"open","allowlist":[]}}}' --dir /tmp/my-app
konae tool app_invitations_create '{"projectId":"app_...","emails":["ana@example.com"],"idempotencyKey":"first-invite"}' --dir /tmp/my-app
```

`idempotencyKey` is 8 to 128 characters. A retry with the same key sends nothing again.

## What differs from the editor preview

`konae dev` runs HTTP routes and records Usage locally. It captures email and outbound calls as test events. To run a scheduled mutation or cron job locally, use `konae test schedule`. See [Preview and Deployment differences](../divergences.md) for what you can test in each place.

## Read next

- [Add a Server Action](./add-a-server-action.md)
- [Rehearse a source change locally](./rehearse-locally.md)
- [Take the app elsewhere](./take-the-app-elsewhere.md)
- [CLI reference](../cli.md)
- [The Capsule](../capsule.md)

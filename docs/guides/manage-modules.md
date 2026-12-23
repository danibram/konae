# Manage app modules

A module turns an app capability on and holds its options. The editor calls them features and lists them in **Settings > Features**. Read modules with `modules_read`, change one with `module_set`, then read it back.

Server Actions, accounts and capabilities such as Documents and App MCP have module switches. FTP / FTPS uses app destinations and an installation listener. [What Konae offers](../what-konae-offers.md#turn-a-piece-on) explains when to use each capability.

## In the editor

1. Open **Settings > Features** on a published app and find the feature.
2. Turn its switch on. If it needs another feature, the editor offers to turn on both.
3. Set its options, if it has any, and save them.

The change applies to the live app without a deploy. If a draft uses a feature that is off, the deploy dialog names it and opens this section. The rest of this page covers the same change over MCP.

## Before you start

- **A door.** **Settings > Features** in the editor lists the optional modules. App accounts, the `auth` module, are in **Settings > Access > Sign-in**. An outside agent uses `modules_read` and `module_set` on the owner's MCP. The build agent uses both tools from the editor chat and asks the owner to confirm each change.
- **A published app.** In the editor, Features lists what each module does and has no switches until the first publish. [Before the first publish](#before-the-first-publish) covers a new app.

## Turn on an app module

1. **Read the modules.** On an existing Deployment, read `session_inspect.can` and call `modules_read { projectId }`. Check the module's permission and dependencies.
2. **Turn on each dependency that is off.** In the editor, a feature that needs another one offers to turn on both. Over MCP, call `module_set { projectId, module, on: true, expected }`. Pass `modules.<name>.state` from `modules_read` as `expected`. Read back each change with `modules_read`. The build agent asks you to confirm each change in the editor.
3. **Turn on the module you need.** Then save and verify the app declarations.
4. **Publish and test.** Publish, read the active release with `project_inspect`, and test the feature on the app's address.

Read [Documents](../documents.md), [App MCP tools](../mcp-app-tools.md), or [File intake](../file-intake.md) for the module you want. The installation operator sets up the native Typst binary, [the FTPS listener](../ftps.md), and OAuth client registrations for external App MCP clients.

## Check it worked

After a successful change, read `modules_read` to confirm the new state. Then open the app's address and use the feature the module turned on.

## Read and change a module

`modules_read` shows every module, its state, switch availability, options, permission and current behavior. `module_set` takes the module name, the change and the state you read as `expected`. The tool refuses a stale state with `module.changed`. Read `modules_read` again before retrying.

Publishing a Capsule with a cron job enables Functions and the Actions its target needs. Server functions in **Settings > Features** lists the published cron jobs. Read [Server functions](../functions.md#run-a-function-on-a-cron-schedule) for the cron setup.

## Choose passkeys

Public and private apps can use passkeys. Turn on Auth and use a separate HTTPS hostname. In a public app, call `miniapp.auth.signIn()` or link to `/_konae/login` where users need to sign in. A public app can also [draw that page itself](./draw-your-own-access-pages.md). Disable shared paths. In `konae.json`, keep `signInMethods` and `signupPolicy` at the top level.

For a published app, read `modules_read` and pass the full `modules.auth.state` back as `expected` to `module_set` with `module: "auth"` and `on: true`. Choose the options that match the existing accounts.

| Goal | Options |
| --- | --- |
| Keep email sign-in and add passkeys | `{"signInMethods":["password","passkey"]}` |
| Keep email and Google sign-in and add passkeys | `{"signInMethods":["password","google","passkey"]}` |
| Start with only passkeys, without accounts or pending invitations | `{"signInMethods":["passkey"],"signupPolicy":{"mode":"invitation","allowlist":[]}}` |
| Let anyone create an account with only a passkey, beside email sign-in | `{"signInMethods":["password","passkey"],"signupPolicy":{"mode":"open","allowlist":[],"passkeys":true}}` |
| Let anyone create an account, with passkeys as the only method | `{"signInMethods":["passkey"],"signupPolicy":{"mode":"open","allowlist":[],"passkeys":true}}` |

This change needs `manage_users`. Read `modules_read` again and check the methods, policy and `auth.current.passkeyOrigin`. The owner [manages enrollment in App accounts](../accounts-and-access.md#manage-passkeys-in-app-accounts). An agent cannot obtain enrollment links.

## Search app data

Turn on `search` alongside `actions` to index selected columns for full-text search inside the app. Follow [Search app data](./search-app-data.md) to choose columns in the editor, write a query, and check its results.

Try the [trail catalog](../../examples/trail-catalog/README.md) for a small FTS5 index with fixed sample data. Searching for `bosque` returns two routes.

## Extract text from files

Turn on `ocr` alongside `files` and `functions` to read text from PDFs and images. Follow [Extract text from files](./extract-text-from-files.md) to scan an upload or a File intake version.

## Configure search listing

Turn `seo` on to list titled pages. Its options choose the canonical address (`domain`, `hostname` or `path`) and an image path from the app's published files. Leave the canonical option unset to use the default address.

Search listing in **Settings > Features** and `modules_read` show the canonical address currently in use, why it was selected, a sitemap link and pages left out because they have no title. The Kernel serves the sitemap at `/sitemap.xml`.

The editor preview writes no canonical, card, `robots.txt` or sitemap. `konae dev` writes them using the local host as the address. Check search listing on `konae dev` or a published Deployment.

## Receive files over FTPS

FTP / FTPS has no module switch. The installation operator configures the listener and optional TLS files in `$KONAE_DATA_DIR/ftp.json`. The app declares destinations in `app/ftp.json`. Each destination defaults to `transport: "tls-required"`. To accept unencrypted FTP, set `transport: "plain-allowed"` and ask the operator to enable `allowPlainFtp`. A listener without certificates accepts only these destinations. [Get files into the app](../what-konae-offers.md#get-files-into-the-app) compares FTPS with Files and File intake.

| Destination | For | Needs | Credential |
| --- | --- | --- | --- |
| `member` | A signed-in app user uploads a file | `auth` and `files` | Expires after 10 minutes and accepts one confirmed upload |
| `device` | A team or a device | Not the app's `file-intake` or `actions` module | Permanent. An owner with `manage_users` issues, rotates and revokes it through the FTPS credential tools. It names one destination and accepts multiple uploads |

A `member` upload becomes a Files entry that stays private to its owner, including when `files.fileAccess` is `app-users`. The Kernel records `device` uploads as durable Intake data.

App declarations travel with the folder through `konae pull` and export. Listener settings, TLS files and credential hashes stay with the installation. Rotating a device credential takes effect on the running listener and does not require publish. Read [Receive files over FTPS](../ftps.md) for the declaration, the credential tools and the operator setup.

## Before the first publish

For a local app or a first CLI publish, set each required module's `on` field under `modules` in `konae.json`.

In the web editor, **Settings > Features** has no switches until the first publish, which turns on the modules the app's files use. If a declaration needs a module that `konae.json` turned off, publish the base app first and turn the module on before adding that declaration.

## For people who change Konae

The contract in `src/sdk/contract.ts` lists each switch and its agent rule.

## Read next

- [What Konae offers](../what-konae-offers.md)
- [Pick the smallest piece](../pieces.md)
- [Receive files over FTPS](../ftps.md)
- [MCP tools and guide topics](../mcp-tools.md)

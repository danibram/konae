# Pick the smallest piece

Each row names a need, the smallest piece that meets it, and what to avoid instead.

Pick the smallest piece that does the job. Prefer a declaration inside the Capsule over a new platform resource, a second process or a second database door. The table is the same one the `pieces` topic of `platform_guide` returns and `AGENTS.md` holds, so an agent and a person read the same rows. [What Konae offers](./what-konae-offers.md) explains when to pick each piece, with diagrams and examples.

## The table

| Need | Use | Not |
| --- | --- | --- |
| Page and rows the app owns | Capsule + Server Actions | Raw SQL from the browser |
| Visitor or app user reads or writes a row | Named Server Action with access and actor bindings | Owner `database_execute` in the app UI |
| Mutation matched no row | `guard` on that mutation | A second check statement |
| Email when a row changes | `notify` on that mutation | Browser mail or a call action for mail |
| Run one SQL mutation on an interval or at a UTC time | `schedule` on a no-input mutation | External cron |
| Run scheduled JavaScript or use a cron expression | `crons.json` and a Function with scheduled access | External cron |
| Owner-facing occurrence | `signal` on a mutation, or `kind: signal` | A side table only the agent reads |
| Another service calls this app | Turn on `http` with `module_set`, then declare it on an anonymous action with callers / signature / key | A call action (that is outbound) |
| Code between an HTTP request and the rows | A server function in `functions.json`, with its actions allowlist | A Server Action with string-built SQL, or a call action |
| This app calls another host | Turn on `calls` with `module_set`, then declare `kind: call` | `fetch` of a secret from the browser |
| Uploaded files | `miniapp.files` | Large bytes in a SQLite column |
| Issue a private PDF | Documents, an `issue` mutation and a named download query | A public Files upload |
| Give an external MCP client read access to app rows | App MCP and an authenticated query with an `mcp` declaration | Owner MCP credentials |
| Accept file versions from a device or test fixture | File intake with a declared source and an optional Action or Function consumer | A browser Files upload |
| Receive files over FTPS | `app/ftp.json` destinations and the installation's FTPS listener | A File intake source for the new device path |
| Keep a legacy FTPS intake binding | An existing installation credential bound to a published File intake source | A new app destination |
| Every signed-in user reads every uploaded file | `files.fileAccess` set to `app-users` | Each upload as public |
| Who may create an app account | Signup Policy and invitations | A homemade users table that bypasses Runtime Actor |
| The app's own sign-in page | miniapp.auth and pages/auth/ | fetch to /_konae/auth |
| An administrator inside the app | A role column in the app's own table, checked in SQL | An owner account inside the app |
| Turn an app capability on or set its options | `modules_read` and `module_set`, then read it back with `modules_read` | A separate tool or a setting in the Capsule |
| Be listed in search | Turn on `seo` with `module_set`, after `modules_read` | Assume a public app is listed |
| A short link on the installation's domain | path address (`path_set`) | A custom domain when DNS is not yours |
| Take the app elsewhere | export and import of the app folder | Copy (moves the installation) |
| Debug or rehearse a source change against published rows | `konae pull --data-only`, `dev --reset`, local `dev`, then `rehearse` | Publishing to find out |
| Put data from the folder, or from another system, into the published app | `konae push` (an import of the folder's `data/`, after a backup) | A migration script that drives transfers and imports by hand |
| See the email, calls, scheduled runs and Signals of a local run | `konae events` | Reading the Kernel's files by hand |

## The unit

The app folder is the app: `konae.json`, `app/`, `dist/` and `data/` with its database, accounts, files and Usage. The Kernel keeps it under `apps/<id>/`, and an export hands the same folder over.

## Where each piece is explained

- `guard`, `notify`, `schedule`, `signal`, `http` and `kind: call` are on [Server Actions](./server-actions.md).
- A server function in `functions.json`, `crons.json` and scheduled Function access are on [Server functions](./functions.md). The cron part is [Run a function on a cron schedule](./functions.md#run-a-function-on-a-cron-schedule).
- Signup Policy, invitations and roles kept by the app are on [Accounts and access](./accounts-and-access.md). [Draw your own access pages](./guides/draw-your-own-access-pages.md) has a complete sign-in, invitation and password page to copy.
- [Manage app modules](./guides/manage-modules.md) covers `modules_read` and `module_set` in the editor, over the owner's MCP and before the first publish.
- [Documents](./documents.md), [App MCP tools](./mcp-app-tools.md) and [File intake](./file-intake.md) describe their app declarations and how to verify them. [FTPS](./ftps.md) covers app destinations, credentials, the installation listener and the legacy File intake binding.
- `miniapp.files` and the `files.fileAccess` module option, which the owner sets with `module_set`, are in the [upload files](./guides/upload-files.md) guide.
- A path address is in [Give the app an address](./guides/give-the-app-an-address.md).
- Export and import are in the [take the app elsewhere](./guides/take-the-app-elsewhere.md) guide.
- `konae pull --data-only`, `dev --reset` and `rehearse` are in [Rehearse a source change locally](./guides/rehearse-locally.md). `konae pull` is an export of the published data, and `dev --reset` is its import into the local folder.
- `konae push` and `konae events` are in the [CLI reference](./cli.md).

## Read next

- [What Konae offers](./what-konae-offers.md), the same pieces with diagrams and examples
- [Server Actions](./server-actions.md)
- [Concepts](./concepts.md)
- [MCP tools and guide topics](./mcp-tools.md)

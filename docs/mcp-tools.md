# MCP tools and guide topics

This page lists every tool of the owner's MCP on `/mcp`, the permission each needs and the read-back after each write. It lists the guide topics too.

Use the owner's MCP to manage apps. An app user's agent that reads its own rows uses [App MCP](./mcp-app-tools.md) instead, as [Send things out of the app](./what-konae-offers.md#send-things-out-of-the-app) explains.

An agent operates Konae through these tools. The editor calls the same tools with the owner's browser session, so a person and an agent meet the same checks. [The reference](./reference/README.md) gives each tool's arguments, answers and refusals.

## Connect

Configure the endpoint `<editor origin>/mcp` in an MCP client. After connecting, call `session_inspect` and `platform_guide` with topic `rules`.

| Installation | Editor origin |
| --- | --- |
| `bun run dev:local` | `http://localhost:4173` |
| Compose | `http://app.localhost:8080` |
| `KONAE_DOMAIN` set | `https://app.<domain>` |

A client connects in one of two ways.

- **OAuth.** The client discovers the server and opens a consent screen in the browser. The flow uses PKCE S256. `konae login --browser --export-data` uses the loopback flow.
- **A header.** A client that supports headers sends a delegated token from `konae login` or `token_create`.

```text
Authorization: Bearer YOUR_TOKEN
```

The owner sign-in page at `/_konae/owner/login` opens a browser session. From that session the owner can create a delegated token for 1, 7 or 30 days, capped at one hour under Clerk.

| OAuth client | Permissions | Token |
| --- | --- | --- |
| Redirects to `localhost`, `127.0.0.1` or `[::1]` | `read`, `write`, `publish` and `manage_users`, and may also request `export_data` | 24 hours |
| Any other client | `read`, `write`, `publish` and `manage_users` | One hour |

Clerk caps every token at one hour. Tokens have no refresh token. Consent describes the granted permissions and token expiry. It does not promise rollback.

### Call a tool

The endpoint takes one JSON-RPC 2.0 request per POST and needs no `initialize` first. A tool's answer is in `result.content[0].text`, and `result.structuredContent.result` holds the same value as JSON.

```sh
curl -s http://localhost:4173/mcp \
  -H "Authorization: Bearer $KONAE_MCP_TOKEN" -H 'Content-Type: application/json' \
  -d '{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"session_inspect","arguments":{}}}'
```

From a folder you logged in to, `bun run konae -- tool session_inspect --dir ./my-app` makes the same call with the saved token. See [`tool` in the CLI](./cli.md#tool).

## platform_guide topics

`platform_guide` answers one topic at a time. Start with `rules` and `pieces`.

| Topic | What it answers |
| --- | --- |
| `rules` | The yardstick, the first run, the read-back after every write, and the named divergences between preview and published app. |
| `pieces` | Which Capsule declaration to use. Read `moduleSetup` for Documents, App MCP, File intake, FTPS and their setup checks. See [Pick the smallest piece](./pieces.md). |
| `design` | App designs, accent colors, sample markup and arguments for `project_create`. |
| `credentials` | `konae login` and its flags, `login --browser`, `konae secret set`, OAuth, what each permission allows, and the refusal a missing permission gives. |
| `development` | The CLI cycle: `init`, `dev`, `build`, `publish`, `pull`, `push`, `sql`, `events`, `secret`, `hostname`, `contract` and `conform`. |
| `actions` | The `actions.json` format and its rules. |
| `sdk` | The `window.miniapp` modules, rendered from the SDK contract. |
| `publishing` | `konae publish`, then the same release steps as MCP calls, the schema change, the first Signup Policy, the generated hostname, custom domain, path address and maintenance. |
| `users` | Signup Policy, Google sign-in, invitations, app accounts, entering as a user, and roles inside an app. |
| `portability` | Export, running the folder on a `kernel` binary without Konae, and import into a new or an existing app. |
| `refusals` | Every code a refused Capsule answers, with who fixes it and a one-line remedy. |

## Permissions

The catalog of tools depends on the credential. `session_inspect` returns `can` for the scopes the credential holds. Decide from `can`, not from memory of which flag login took.

A call to a tool outside the credential's list answers `Unknown tool or insufficient permission.` and includes a remedy when available.

| Permission | Tools |
| --- | --- |
| None | `platform_describe`, `platform_guide`, `session_inspect` and `mail_status` |
| `read` | `projects_list`, `project_inspect`, `project_sources_read`, `release_read`, `domain_read`, `path_read`, `maintenance_read`, `contact_email_read`, `modules_read`, `secrets_list`, `api_keys_list`, `project_files_list`, `signals_read`, `usage_summary`, `usage_overview`, `calls_read`, `notices_read`, and `database_execute` reads |
| `write` | `project_create`, `project_sources_save`, `project_delete`, `project_dependencies_edit` and `database_execute` writes |
| `publish` | `release_plan`, `release_apply`, `secret_set`, `secret_delete`, `api_keys_create`, `api_keys_revoke`, `hostname_set`, `domain_set`, `domain_clear`, `path_set`, `path_clear`, `maintenance_set`, `contact_email_set`, `module_set`, `project_import`, and `initialSignupPolicy` on a first release |
| `write` or `publish` | `project_build` and `project_build_cancel` |
| `read`, `write` or `publish` | `project_build_read` and `project_build_review` |
| `manage_users` | `module_set` for `auth`, `app_users_list`, `app_user_suspend`, `app_user_resume`, `app_user_enter`, `app_user_verify` and `app_user_send_verification` from the owner's browser session, the `app_invitations` tools, and `ftps_credentials_list`, `ftps_device_create`, `ftps_device_rotate` and `ftps_credential_revoke` |
| `export_data` | `project_export` and reading its downloads |
| `write` or `publish` | `project_build`, `project_build_cancel` |
| `read`, `write` or `publish` | `project_build_read`, `project_build_review` |
| `write` | `project_dependencies_edit` |
| The owner's browser session | `tokens_list`, `token_create`, `token_revoke`, `app_user_enter`, `app_user_verify` and `app_user_send_verification` |

| Transfer tool | Needs |
| --- | --- |
| `transfer_begin`, `transfer_write`, `transfer_complete` | `write` or `publish` |
| `transfer_read`, `transfer_status` | `read`, or `export_data` for an export's downloads |
| `transfer_cancel` | `read`, `write`, `publish` or `export_data` |

A delegated token cannot create tokens or add permissions to itself. Run `konae login` again with the flag.

[Transfer grants and cleanup](#transfer-grants-and-cleanup) covers project grants on transfers.

## Tools by group

| Group | Tools |
| --- | --- |
| Discovery | `platform_describe`, `platform_guide`, `session_inspect`, `mail_status`, `projects_list`, `project_inspect` |
| Projects | `project_create`, `project_sources_read`, `project_sources_save`, `project_delete` |
| Managed builds | `project_build`, `project_build_cancel`, `project_build_read`, `project_build_review`, `project_dependencies_edit` |
| Owner data | `database_execute` |
| App export and import | `project_export`, `project_import` |
| Managed builds | `project_build`, `project_build_read`, `project_build_cancel`, `project_build_review`, `project_dependencies_edit` |
| Publishing | `release_plan`, `release_apply`, `release_read` |
| Signup policy and sign-in methods | `modules_read`, `module_set` on `auth` |
| Signing secrets | `secrets_list`, `secret_set`, `secret_delete` |
| API keys | `api_keys_list`, `api_keys_create`, `api_keys_revoke` |
| Uploads | `project_files_list` |
| Generated hostname | `hostname_set` |
| Custom domain | `domain_read`, `domain_set`, `domain_clear` |
| Path address | `path_read`, `path_set`, `path_clear` |
| Maintenance | `maintenance_read`, `maintenance_set` |
| Contact email | `contact_email_read`, `contact_email_set` |
| Modules | `modules_read`, `module_set` |
| Usage and Signals | `usage_summary`, `signals_read`, `usage_overview` |
| Calls and notices | `calls_read`, `notices_read` |
| App users and invitations | `app_users_list`, `app_user_suspend`, `app_user_resume`, `app_user_enter`, `app_user_verify`, `app_user_send_verification`, `app_invitations_create`, `app_invitations_list`, `app_invitation_resend`, `app_invitation_revoke` |
| Transfers | `transfer_begin`, `transfer_status`, `transfer_write`, `transfer_complete`, `transfer_read`, `transfer_cancel` |
| Function preparation | `function_candidate_check` |
| Credentials, owner session only | `tokens_list`, `token_create`, `token_revoke` |
| App runtime, with an app session | `auth_session`, `auth_logout`, `actions_invoke`, `files_list`, `files_upload`, `files_read`, `files_update`, `files_delete` |
| App accounts, before sign-in | `auth_signup`, `auth_verify`, `auth_recover`, `auth_reset` |

Turn on incoming routes with `module_set` for `http`, and outgoing call actions with `module_set` for `calls`. Each requires `actions`. Read the current state with `modules_read` first, and read it back after the change.

API keys stay separate operations. Creating a key requires `http`. Listing and revoking keys stay available with `http` off. `connects` stays in the Capsule manifest because it controls the page's `connect-src`.

[The walkthrough](./mcp-walkthrough.md) runs the tools in order on one app.

For managed builds, check `buildWorkerAvailable` in `session_inspect` before queuing work. Build jobs compile saved or uploaded source files. A review opens the built pages and Functions at a temporary address. A separate release publishes the reviewed build. [Build and publish](./reference/projects-and-releases.md#build-and-publish)

### Query published rows and correct a field

Use the owner's `/mcp` endpoint. Check `session_inspect.can.read` and the project grant first. Call `database_execute` with `operation` set to `inspect` to see the tables. Then select the fields you need. The `query` operation accepts one read-only SELECT with a numeric LIMIT from 1 to 1000 and returns up to 2 MiB. The general `sql` operation requires write permission even for a SELECT.

```json
{
  "projectId": "app_tasks",
  "operation": "query",
  "input": { "sql": "SELECT rowid AS task_row, title FROM tasks WHERE id = 7 LIMIT 1" }
}
```

If the owner requested a correction, check `session_inspect.can.write` and use the row ID and value you just read. For example, if the query returned `task_row` 7 and title `Draf`, call `database_execute` with these arguments.

```json
{
  "projectId": "app_tasks",
  "operation": "update-cell",
  "input": {
    "tableName": "tasks",
    "edits": [{ "rowId": 7, "columnName": "title", "expected": "Draf", "value": "Draft" }]
  }
}
```

Konae rolls back the batch if a field no longer matches. Run the query again and check the saved value before reporting success or retrying. External MCP clients handle owner approval themselves.

The editor agent uses `preview_query` for test rows and `database_execute` for published data. Approving a query lets the editor run it. The editor keeps results, table pages, field verification and database error details private. Schema inspection gives the agent table and column names. To share data with the model, select rows and columns, review the highlighted cells and choose **Share with model**. The conversation can retain that selection. Closing the dialog shares no cells.

This review happens in the editor. An external client with owner MCP access receives the results its credential permits directly.

### App runtime tools

The runtime endpoint is `/_konae/mcp` on the app's host. Its tools are distinct from the owner's operations MCP on `/mcp`. The complete inventory has 18 tools: `auth_session`, `auth_logout`, `actions_invoke`, `files_list`, `files_read`, `files_upload`, `files_update`, `files_delete`, `transfer_read`, `transfer_status`, `transfer_cancel`, `transfer_begin`, `transfer_write`, `transfer_complete`, `auth_signup`, `auth_verify`, `auth_recover` and `auth_reset`.

| Caller | Tools it may call |
| --- | --- |
| A signed-in app user | All 18 |
| An unsigned visitor on a public Deployment | 11: `auth_session`, `actions_invoke`, `files_list`, `files_read`, `transfer_read`, `transfer_status`, `transfer_cancel`, `auth_signup`, `auth_verify`, `auth_recover` and `auth_reset` |
| An unsigned visitor on a private Deployment | Only the four account tools |

## Read back after every write

Every tool that writes has a way to observe its effect through the same door. After a write, call the read-back before retrying or telling the owner it worked. Verify a `service_timeout` or an interrupted call the same way. Bytes in an open transfer are not a Deployment. `transfer_status` reads staging. `project_inspect` reads the current Deployment. If a later publication has replaced it, that read cannot identify the outcome of an earlier plan.

Two writes answer with their own observation, so no second call follows them.

- `transfer_write` answers `nextOffset`, where the next block starts. Call `transfer_status` only to resume after an interrupted call.
- `release_plan` changes nothing live. Pass its `planId` to `release_apply`. A new plan gets a new ID. Repeating an initial package already applied to the project returns its existing plan ID and receipt. This replay can use the original source revision and skips the component uploads.

After `transfer_cancel`, `transfer_status` answers `Transfer not found or expired.`, and that answer is the cancel confirmed.

| Write | Read-back |
| --- | --- |
| `project_create` | `project_inspect` |
| `project_sources_save` | `project_sources_read` |
| `project_build`, `project_build_cancel`, `project_dependencies_edit` | `project_build_read` by build ID or request ID |
| `project_build_review` | Open the returned URL and verify the artifact digest. |
| `project_delete` | `projects_list` |
| `project_build` | `project_build_read` with the same `requestId` or returned `buildId` |
| `project_build_cancel` | `project_build_read` with the same `buildId` until the job ends |
| `project_dependencies_edit` | `project_build_read` with `dependencyDiff: true` |
| `database_execute` | `database_execute` |
| `secret_set` | `secrets_list` |
| `secret_delete` | `secrets_list` |
| `api_keys_create` | `api_keys_list` |
| `api_keys_revoke` | `api_keys_list` |
| `ftps_device_create` | `ftps_credentials_list` |
| `ftps_device_rotate` | `ftps_credentials_list` |
| `ftps_credential_revoke` | `ftps_credentials_list` |
| `ftps_upload_create` | `ftps_upload_status` |
| `release_apply` | `release_read` with the same `planId` and `projectId` |
| `app_invitations_create` | `app_invitations_list` |
| `app_invitation_resend` | `app_invitations_list` |
| `app_invitation_revoke` | `app_invitations_list` |
| `app_user_suspend` | `app_users_list` |
| `app_user_resume` | `app_users_list` |
| `app_user_verify` | `app_users_list` |
| `app_user_send_verification` | `app_users_list` |
| `app_user_enter` | `auth_session` |
| `hostname_set` | `project_inspect` |
| `domain_set` | `domain_read` |
| `domain_clear` | `domain_read` |
| `path_set` | `path_read` |
| `path_clear` | `path_read` |
| `maintenance_set` | `maintenance_read` |
| `contact_email_set` | `contact_email_read` |
| `module_set` | `modules_read` |
| `transfer_begin` | `transfer_status` |
| `transfer_complete` | `transfer_status` |
| `transfer_cancel` | `transfer_status` |
| `project_export` | `transfer_read` |
| `project_import` | `project_inspect` |
| `token_create` | `tokens_list` |
| `token_revoke` | `tokens_list` |
| `auth_logout` | `auth_session` |
| `auth_signup` | `auth_session` |
| `auth_verify` | `auth_session` |
| `auth_recover` | `mail_status` |
| `auth_reset` | `auth_session` |
| `files_upload` | `files_list` |
| `files_update` | `files_list` |
| `files_delete` | `files_list` |
| `actions_invoke` | `actions_invoke` |

## FTPS credential tools

The app runtime gives a signed-in app user two tools:

- `ftps_upload_create { destination }` starts a member upload;
- `ftps_upload_status { uploadId }` checks it.

The owner tools require `manage_users`.

| Owner tool | What it does |
| --- | --- |
| `ftps_credentials_list { projectId }` | Reads the credentials. Read it after each owner change |
| `ftps_device_create { projectId, destination, label }` | Creates a device credential |
| `ftps_device_rotate { projectId, credentialId }` | Replaces its password |
| `ftps_credential_revoke { projectId, credentialId }` | Revokes it |

Create and rotate return the password once. List, revoke and status never return it. Keep the password out of prompts, audit records, generated app files and conversation history. Read [Receive files over FTPS](./ftps.md) for the two destination kinds and their access rules.

## Publish static assets

Use [`assets/`](./cli.md#publish-static-assets) for media, fonts and other files that ship with a release. The owner needs `read` to inspect the project and `publish` to upload assets. Check `session_inspect` for both grants.

Call `project_inspect` with the following arguments to get the published `assets` map. Each key is a path relative to `assets/` and each value is its lowercase SHA-256. Ordinary inspections omit the map.

```json
{"projectId":"my-app","includeAssets":true}
```

1. List the complete target set in a compact UTF-8 JSON array. For each file, include `path`, `size` in bytes and `sha256`. Add `reuse: true` only when the file at that path already has the same size and digest.
2. Append one LF byte to the JSON, then append each file's raw bytes in index order. Skip bytes for reused entries. The index including LF can use 24 MiB. The files can total 256 MiB across 50,000 paths, including reused files.
3. Start `transfer_begin` with `projectId`, `component: "assets"`, `size` and `sha256` for the entire bundle. Write the chunks with `transfer_write`, call `transfer_complete` and verify the checksum and size through `transfer_status`.
4. Pass the transfer ID as `assetsTransferId` at the step that selects the files.

| Workflow | Where to pass `assetsTransferId` |
| --- | --- |
| Local build | `release_plan` alongside the build upload |
| Managed build | `project_build` before `project_build_review`. The build reference carries the files into `release_plan` |
| Import into an existing app | `project_import` with `replace: "sources"` or `replace: "both"` |

For a managed upload, include `assetsDigest` in the candidate identity. Sort the index by the UTF-8 bytes of each path. Serialize each entry with keys `path`, `size` and `sha256` in that order. Hash the compact UTF-8 JSON array with SHA-256, excluding the LF and any `reuse` flags. The review serves those files. Once the job is queued, you can cancel the upload. A managed `release_plan` refuses a replacement transfer.

For a release, check `assets.files`, `assets.bytes` and `assets.sha256` on the plan. Call `release_apply` after confirmation, then `release_read` for the receipt. After a release or import, repeat the inspection to verify the published paths and hashes.

Omitting the upload keeps the current assets. To clear them, upload `[]` followed by LF. The Kernel rejects a release that still references a removed asset in HTML or CSS.

## Transfer grants and cleanup

A live transfer with a project ID needs that project's grant. A consumed transfer ID retained in a release plan still has a project mapping and needs the same grant.

A scoped credential can act only on the existing project IDs it names and cannot create a project. It cannot cancel an active upload without a project ID, because Konae cannot check its grant. Only an unknown or missing ID with no retained project mapping takes the scope-only no-op path.

After a successful `release_apply`, Konae cancels the release JSON upload, separate source and asset uploads and the package component uploads named by the release. The plan stores those IDs. If cleanup fails after confirmation, Konae still returns the receipt. Replaying `release_apply` with the same plan ID returns that receipt and retries cleanup.

A failed apply or a plan awaiting schema confirmation leaves its uploads available. `release_plan` alone does not consume them.

## For people who change Konae

The `sdk` topic is rendered from `src/sdk/contract.ts`.

## Read next

- [Pick the smallest piece](./pieces.md)
- [CLI](./cli.md)
- [Accounts and access](./accounts-and-access.md)
- [The Gate and the Kernel](./gate-and-kernel.md)

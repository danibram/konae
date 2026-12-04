# Manage app modules

A module turns an app capability on and holds its options. Read modules with `modules_read`, change one with `module_set`, then read it back.

Server Actions, accounts and capabilities such as Documents and App MCP have module switches. FTP / FTPS uses app destinations and an installation listener. [What Konae offers](../what-konae-offers.md#turn-a-piece-on) explains when to use each capability.

## Before you start

- **A door.** The editor's App settings has a module tab. An outside agent uses `modules_read` and `module_set` on the owner's MCP. The build agent uses both tools from the editor chat and asks the owner to confirm each change.
- **A published app.** In the editor, the module tab shows the project state as read-only until the first publish. [Before the first publish](#before-the-first-publish) covers a new app.

## Turn on an app module

1. **Read the modules.** On an existing Deployment, read `session_inspect.can` and call `modules_read { projectId }`. Check the module's permission and dependencies.
2. **Turn on each dependency that is off.** Call `module_set { projectId, module, on: true, expected }`. Pass `modules.<name>.state` from `modules_read` as `expected`. Read back each change with `modules_read`. The build agent asks you to confirm each change in the editor.
3. **Turn on the module you need.** Then save and verify the app declarations.
4. **Publish and test.** Publish, read the active release with `project_inspect`, and test the feature on the app's address.

Read [Documents](../documents.md), [App MCP tools](../mcp-app-tools.md), or [File intake](../file-intake.md) for the module you want. The installation operator sets up the native Typst binary, [the FTPS listener](../ftps.md), and OAuth client registrations for external App MCP clients.

## Check it worked

After a successful change, read `modules_read` to confirm the new state. Then open the app's address and use the feature the module turned on.

## Read and change a module

`modules_read` shows every module, its state, switch availability, options, permission and current behavior. `module_set` takes the module name, the change and the state you read as `expected`. The tool refuses a stale state with `module.changed`. Read `modules_read` again before retrying.

Publishing a Capsule with a cron job enables Functions and the Actions its target needs. The module tab lists the published cron jobs. Read [Server functions](../functions.md#run-a-function-on-a-cron-schedule) for the cron setup.

## Search app data

In App settings, open **Modules → Search app data → Choose searchable columns**. Choose a table and its columns, then save. The editor writes `app/search.json` in the app folder. An owner MCP client can save the same declaration with `project_sources_save` and read it back with `project_sources_read`. Publish to apply a new selection.

For example, index `title` and `body` in a `notes` table whose `id` is an `INTEGER PRIMARY KEY`.

```json
{
  "version": 1,
  "indexes": {
    "notes": { "table": "notes", "key": "id", "columns": ["title", "body"] }
  }
}
```

Name the index `__konae_fts_notes` in the query. Bind the search text as an input string. For private notes, bind the signed-in actor's ID and filter the original table in the same query.

```sql
SELECT notes.id, notes.title
FROM notes
JOIN __konae_fts_notes ON __konae_fts_notes.rowid = notes.id
WHERE __konae_fts_notes MATCH ?1 AND notes.owner_id = ?2
LIMIT 20
```

The `search` module requires `actions`. On the first publish, declaring an index turns search on unless the app explicitly sets it to off. For local runs, turn it on under `modules` in `konae.json`. On a published app, use `module_set` and read back with `modules_read`. Konae refuses to turn it off while a published query uses an index. Removing an index leaves the original rows in place. An exported app carries the declaration and rows so the destination can rebuild the indexes.

## Configure search listing

Turn `seo` on to list titled pages. Its options choose the canonical address (`domain`, `hostname` or `path`) and an image path from the app's published files. Leave the canonical option unset to use the default address.

The module tab and `modules_read` show the canonical address currently in use, why it was selected, a sitemap link and pages left out because they have no title. The Kernel serves the sitemap at `/sitemap.xml`.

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

In the web editor, the module tab shows the project state as read-only until the first publish. If a declaration needs a switch that is off, publish the base app first. Turn on the required modules before adding that declaration.

## For people who change Konae

The contract in `src/sdk/contract.ts` lists each switch and its agent rule.

## Read next

- [What Konae offers](../what-konae-offers.md)
- [Pick the smallest piece](../pieces.md)
- [Receive files over FTPS](../ftps.md)
- [MCP tools and guide topics](../mcp-tools.md)

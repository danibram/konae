# One app folder runs with or without Konae

Status: accepted.

An owner can start an app in the editor, edit its files with Git and run it elsewhere. Separate project formats would force the owner to convert the app each time they switch tools.

## Decision

The Kernel is a Rust library and a standalone `kernel` binary that serves folders under `apps/<id>/`. The `konae` binary links the library and adds the editor, projects, owner accounts and owner MCP. The same Kernel enforces app rules in both binaries.

### Folder layout

| Path | Authority |
| --- | --- |
| `app/` | Editable text and binary sources. The editor and Kernel share file path, count and decoded-size limits. |
| `konae.json` | App settings, including visibility, signup and [module state](0015-an-app-turns-on-the-modules-it-uses.md). |
| `dist/` and optional `server/` | [Published artifacts](0006-dist-is-the-publishing-contract-and-the-editor-builds-in-the-browser.md) for pages and Functions. |
| `data/` | Business rows, app accounts, Usage, secrets and the file index. The [file store](0009-file-bytes-go-through-one-store-and-the-index-stays-with-the-app.md) can keep bytes in a bucket. |
| `.konae/` | Installation records such as address claims, maintenance state and backups. |

`konae init` writes the sources, settings, developer files and build scripts. A build creates the artifacts. The Kernel creates or opens the data stores. The editor uses saved project sources ahead of browser backups. A draft can change while the applied settings and artifact identity stay fixed for the [live release](0005-schema-sql-is-the-only-model-and-a-release-is-all-or-nothing.md).

### Owners and app users

Konae authorizes owners to manage projects. The Kernel authenticates app users against each app's own accounts. An app that needs administrators stores roles in its tables and checks the actor in SQL. Making an owner an administrator in every app would leave the previous owner in control after a move.

An owner can enter as an active user through a one-time link. Konae audits the entry and marks the session so Usage and Signals exclude it from that user's activity. Standalone `kernel` commands call the same operations locally. `kernel enter` records the machine login in the Kernel log. An admin page on the app's origin would expose owner controls to app scripts.

## Consequences

The [export boundary](0008-an-app-leaves-by-export-and-returns-by-import.md) follows an allowlist of data components. Keeping secret values in `data/secrets.sqlite` lets a standalone Kernel use them while excluding the whole file from export. Storing them beside portable accounts would make every export depend on correctly stripping secret rows. See the [folder layout](../architecture.md#the-app-folder) and [product vocabulary](../../CONTEXT.md).

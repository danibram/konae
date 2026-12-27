# Konae overview

Konae lets you build a small web app in the editor or by editing files on your computer. Both ways give you the same app folder.

## Start

| I want to | First step | What I need |
| --- | --- | --- |
| Describe an app in the browser | [Request an invitation](https://konae.app/p/invitation/), then [follow the editor guide](./guides/first-app-from-the-editor.md) | An owner account on konae.es. The build agent also needs a model API key. |
| Try an app on my computer | [Run a shared list with the CLI](./guides/edit-files-with-the-cli.md) | The `konae` command. You can run the app without an account. |
| Publish media or fonts with my app | [Add static assets](./cli.md#publish-static-assets) | An app folder and a credential with `read` and `publish` |
| Host Konae on my server | [Start the Docker container](../README.md#run-it-in-docker) | Docker |
| Change Konae itself | [Run the source code locally](../README.md#run-it-locally) | Bun and Rust |

## What you get

Suppose you want a list for a weekend trip. In the editor, ask for "a shared packing list where anyone with the link can add items and tick them off". Try it in **Preview**. Press **Apply** to keep the change in your project.

On your computer, use the `tasks` template with `konae init`. Run `konae dev` to try the list locally. Publishing is a separate step.

```mermaid
flowchart TB
  E["Editor<br/>Describe the app"] -->|Deploy| K["The Kernel checks<br/>the app's rules"]
  C["CLI<br/>Edit the files"] -->|konae publish| K
  K -->|Checks pass| A["Published app"]
  A -->|Share the URL| U["People use<br/>the app"]
  A -->|Export with data| F["Run the folder<br/>on another server"]
```

Press **Deploy** in the editor or run `konae publish` to give the app a web address. The Kernel checks the app's rules before it goes live. Share the address for people to use the app. To run it elsewhere, export the folder with its data.

## Check that it works

1. Open the published address. For a private app, sign in with an app account.
2. Add an item such as "Tent" and reload the page. The item should still be there.
3. Open the published address in another browser. For a public shared list, you should see "Tent" there too.

The published app starts with its own database. Items you added in Preview or with `konae dev` stay in those test databases. See [Preview and Deployment differences](./divergences.md).

## Take it elsewhere

[Export the app with its data](./guides/take-the-app-elsewhere.md). The folder carries the pages, app accounts, rows, uploaded files and access rules. You can run it on a standalone Kernel or import it into another Konae installation. Your owner account stays on the original installation.

## Words to know

| Term | Meaning |
| --- | --- |
| Konae | The platform you use to create, publish and manage apps. |
| Installation | One running copy of Konae and its data. You can use konae.es or host your own. |
| Editor | The web app where you describe an app, edit files and try changes. |
| CLI | The `konae` command you run in a terminal. |
| Kernel | The server that runs apps. The standalone `kernel` binary can run exported folders. |
| Owner | A person with a Konae account who manages projects on an installation. |
| App user | A person with an account inside one app. |
| [App folder](./architecture.md#the-app-folder) | The app's settings, source files, built pages and data. |
| [Capsule](./capsule.md) | The editable files in the app folder's `app/` directory. |
| [Server Action](./server-actions.md) | An operation the page calls by name. Queries and mutations each run one SQL statement on the server. |
| [Validation Gate](./gate-and-kernel.md) | The editor checks your changes before **Apply**. The Kernel enforces the shared rules when you publish. |

## Where the data and the permissions come from

| File | What it controls |
| --- | --- |
| `konae.json` | Visibility determines who can open the app. The Signup Policy determines who can create an app account. The owner changes both on a published app [without a deploy](./accounts-and-access.md#make-the-app-private-or-public). |
| `app/schema.sql` | The tables in the app's SQLite database. Konae asks for confirmation before a release drops a table or column. |
| `app/actions.json` | Who can call each Server Action and which rows its SQL reads or changes. |

For a private packing list, require sign-in and filter each query by the caller's ID. Sign-in alone lets the app identify the caller. The SQL decides which items that person sees. See [Accounts and access](./accounts-and-access.md#who-may-read-a-row).

## For agents

The editor, CLI and external agents publish through the owner's MCP endpoint at `/mcp`.

1. Call `platform_describe` and `projects_list`. Read the `rules` and `pieces` topics of `platform_guide`.
2. Check `session_inspect` and its `can` map. Creating a project and saving files require `write`. Deployment requires `publish`.
3. Call `release_plan`, review the plan, then call `release_apply`. Read the receipt with `release_read` using the project and plan IDs. Check the live address with `project_inspect`.

After each write, follow the read-back in `rules` before retrying or reporting success. To check an Action Contract, run `konae conform` against `action-contract.json` on a test deployment. See [MCP tools and guide topics](./mcp-tools.md) and the site's `llms.txt`.

## What Konae is for

You can start in the editor, change the files in a terminal and take the app to another machine. The same rules still apply. For example, a query that reads rows needs a [LIMIT](./gate-and-kernel.md#the-limit-rule) in the editor and on the destination Kernel. The app controls who can open it and which rows each user can read.

## Read next

- [What Konae offers](./what-konae-offers.md), how to choose a feature for your app
- [Concepts](./concepts.md), the words the rest of the docs use
- [The Capsule](./capsule.md), the files of an app
- [Pick the smallest piece](./pieces.md), which declaration fits a need
- [Draw your own access pages](./guides/draw-your-own-access-pages.md), so a public app signs people in with its own design
- [Rehearse a source change locally](./guides/rehearse-locally.md), against a fresh copy of the published data
- [Carry data through schema changes](./guides/schema-transformations.md)
- [Example apps](./examples.md)
- [Operate an installation](./operate.md), for whoever runs a Kernel
- [Choose a recovery path](./reference/store-inventory.md#which-operation-to-run) after losing a disk or changing the wrong rows
- [Move an existing S3 installation to one folder per app](./operate.md#move-an-installation-to-one-folder-per-app)
- [Run Konae on persistent disk with an S3 replica](./disk-async.md), an experimental storage mode

# Konae overview

Konae helps you build a small web app, such as a sign-up sheet, a room booking app or a members' area. You can describe it in the editor or edit the app's files with the CLI. After publishing, the app has a web address you can share. You can export the app folder with its accounts, data and access rules and run it elsewhere.

## What you get

A Konae app keeps its pages, database, accounts and uploaded files in one folder. Both ways to build it use that same folder.

- **In the editor.** Describe the app in plain words. A build agent writes the files. Try the result in Preview, press **Apply** to keep the change, then **Deploy** to publish it.
- **In a folder.** Write the files yourself with the `konae` CLI, run them on your machine, and publish them.

An agent uses the owner's MCP at `/mcp` to do the same work. With `write` it creates the project and saves the files. With `publish` it deploys. [MCP tools and guide topics](./mcp-tools.md) lists the calls, and the read-back for each one.

The published app uses its own database and access rules. You can add file uploads, email, scheduled work or webhooks as the app needs them. [What Konae offers](./what-konae-offers.md) explains when to use each feature.

## Start

Pick where you want the app to run first:

| Where | Start here | You need |
| --- | --- | --- |
| On your computer (no account) | Download the CLI, run `konae init` and `konae dev` ([CLI guide](./guides/edit-files-with-the-cli.md)) | The `konae` binary. No account, Bun or Rust. |
| On konae.es | [Request an invitation](https://konae.app/p/invitation/), then [build in the editor](./guides/first-app-from-the-editor.md) at `https://app.konae.es` | An invitation code and an Anthropic, OpenAI or OpenRouter API key. |
| On your own server | Start the container with `docker run` ([Docker quickstart](../README.md#run-it-in-docker), [Operate an installation](./operate.md)) | Docker. |
| Contributing to Konae | Clone and run `bun run dev:local` ([Run it locally](../README.md#run-it-locally)) | Bun and Rust. |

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

The editor and the CLI both publish through that MCP. An outside agent can call it directly. The editor's Validation Gate checks a change before you apply it. The Kernel enforces the same app rules when you publish and when you run the folder elsewhere. [Preview and Deployment differences](./divergences.md) names what the editor preview cannot run.

## Words to know

| Term | Meaning |
| --- | --- |
| **Konae** | The platform: editor, build agent, owner accounts, owner MCP (`/mcp`) and project list. |
| **Installation** | One running Konae and its data. konae.es is one; your own server is another. |
| **Editor** | The web app where an owner describes or edits apps and deploys them. |
| **CLI** | The `konae` command for creating, running locally, rehearsing and publishing an app folder. |
| **Kernel** | The server that runs apps. Konae embeds one; the standalone `kernel` binary runs app folders without Konae. |
| **Owner** | A person with a Konae account on an installation who creates, publishes and exports apps. |
| **App user** | A person with an account inside one app. The account lives in the app folder and moves with it. |
| **[App folder](./architecture.md#the-app-folder)** | Everything an app is: `konae.json`, sources in `app/`, built pages in `dist/` and data in `data/`. |
| **[Capsule](./capsule.md)** | The editable `app/` folder: pages, scripts, `schema.sql`, `actions.json` and optional Functions. |
| **[Server Action](./server-actions.md)** | A named SQL statement in `actions.json`. Pages send the name and input; SQL stays on the server. |
| **Validation Gate** | The editor check before **Apply**. The Kernel enforces the same rules with the same words at publish. |

## Where the data and the permissions come from

The app's own files state them, and the Kernel enforces them on every installation the app runs on.

- `app/schema.sql` declares the tables. A publish changes the app's SQLite database to match, and asks before it deletes a table or a column.
- `app/actions.json` lists every Server Action and who may call it. On a public app, an `anonymous` action can accept calls from a signed-out visitor. An `authenticated` action requires an app account. To restrict an action to app administrators, store the role in the app's own table and have the action's SQL check it.
- `konae.json` holds the visibility, public or private, and the Signup Policy, which says who may create an app account: Open, Allowlist, Invitation only or Closed.

[Accounts and access](./accounts-and-access.md) has the details.

## Check that it works

A green button is not proof. Check the app the way a user meets it:

1. Open the Deployment URL.
2. Use one feature that reads or writes a row. That calls a Server Action on the Kernel.
3. Over MCP, read the project back with `project_inspect`.

After any write through MCP or the editor, read the result back through the same door before you retry or tell anyone it worked. The `rules` topic of `platform_guide` lists the read-back for each write tool. When you are checking a contract, run `konae conform` against `action-contract.json`.

## Take it elsewhere

Export the app folder with its data. Run it on the `kernel` binary, or import it into another Konae. The export carries the app's accounts, data and rules, and leaves the owner behind. [Take the app elsewhere](./guides/take-the-app-elsewhere.md) shows both.

## For agents

An agent calls `platform_describe` and `projects_list` first, then the `rules` and `pieces` topics of `platform_guide`. Creating a project and saving files needs `write`. Deploying needs `publish`. Call `release_plan`, then `release_apply`, then `release_read` with that plan ID to read its receipt. [MCP tools and guide topics](./mcp-tools.md) lists every topic. The docs site publishes `llms.txt`, which links to the markdown of each page.

## What Konae is for

Konae has five jobs. Every feature has to serve them.

1. A person who does not write code describes an app and gets one that runs.
2. A person who writes code edits the same app's files.
3. Both of them hit the same checks. A query that reads rows names a LIMIT, in the editor and on the Kernel that leaves with the app.
4. Either person can take the app to another machine with its accounts, its data and its rules.
5. Who may open the app, and who may read a row, stay decisions of the app. The host does not replace them.

## Read next

- [What Konae offers](./what-konae-offers.md), every piece with a diagram and an example
- [Concepts](./concepts.md), the words the rest of the docs use
- [The Capsule](./capsule.md), the files of an app
- [Pick the smallest piece](./pieces.md), which declaration fits a need
- [Rehearse a source change locally](./guides/rehearse-locally.md), against a fresh copy of the published data
- [Carry data through schema changes](./guides/schema-transformations.md)
- [Example apps](./examples.md)
- [Operate an installation](./operate.md), for whoever runs a Kernel

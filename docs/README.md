# Konae overview

Konae turns a sentence into a small web app with sign-in, saved data and its own address. The app is one folder, so you can take it to another machine with its accounts, its data and its rules. A person who does not write code describes it. A person who writes code edits the same files. Both hit the same checks.

## What you get

A Konae app keeps its pages, database, accounts and uploaded files in one folder. Both ways to build it use that same folder.

- **In the editor.** Describe the app in plain words. A build agent writes the files, and you press **Deploy**.
- **In a folder.** Write the files yourself with the `konae` CLI, run them on your machine, and publish them.

An agent uses the owner's MCP at `/mcp` to do the same work. With `write` it creates the project and saves the files. With `publish` it deploys. [MCP tools and guide topics](./mcp-tools.md) lists the calls, and the read-back for each one.

From the first publish the app has accounts, its database and an address. Photos, email, timers and webhooks are pieces you add. [What Konae offers](./what-konae-offers.md) shows when to pick each one.

## Start

Pick where the app runs first.

- **On your computer, with no account.** Download the CLI and run `konae init` and `konae dev`. [Make your first app with the CLI](./guides/edit-files-with-the-cli.md) has the commands. Publishing comes later and needs an installation.
- **On konae.es.** konae.es is one installation, open by invitation. [Request an invitation](https://konae.app/p/invitation/), create your owner account with the code, then [make your first app in the editor](./guides/first-app-from-the-editor.md) at `https://app.konae.es`. The build agent needs your own API key from Anthropic, OpenAI or OpenRouter.
- **On your own installation.** One `docker run` of the published image starts the editor and its Kernel, as the repository's [README](../README.md#run-it-in-docker) shows. [Operate an installation](./operate.md) covers the rest. To work on Konae itself, [run it from a checkout](../README.md#run-it-locally).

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

- **Konae** is the platform: the editor, the build agent, the owner accounts and the project list.
- **An installation** is one running Konae with its data. konae.es is one. Your own is another.
- **The editor** is the web page where an owner makes and manages apps. Its build agent writes the app's files from plain words.
- **The CLI** is the `konae` command. It creates an app folder, runs it on your computer and publishes it.
- **The Kernel** is the server that runs apps. Konae has one inside, and the `kernel` binary runs an app folder with no Konae around it.
- **An owner** has a Konae account on an installation and makes, publishes and exports apps.
- **An app user** has an account in one app. The account lives in the app's folder and moves with it. The folder carries no owner.
- **The [app folder](./architecture.md#the-app-folder)** is the app: `konae.json`, the sources in `app/`, the built pages in `dist/` and the data in `data/`.
- **The [Capsule](./capsule.md)** is the part you edit, `app/`: pages, scripts, `schema.sql` and `actions.json`.
- **A [Server Action](./server-actions.md)** is how a page reads or writes the database. It is a named SQL statement in `actions.json`. The page sends the name and the input, and the SQL stays on the server.
- **The Validation Gate** is the editor's check of a change before **Apply**. The Kernel runs the same rules at publish.

## Where the data and the permissions come from

The app's own files state them, and the Kernel enforces them on every installation the app runs on.

- `app/schema.sql` declares the tables. A publish changes the app's SQLite database to match, and asks before it deletes a table or a column.
- `app/actions.json` lists every Server Action with its `access`. `anonymous` lets a signed-out visitor call it, and `authenticated` needs an app account. A role, such as administrator, is a column in the app's own table that the action's SQL checks.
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

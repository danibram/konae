# Konae overview

Konae lets a person who does not write code, and a person who does, make the same small app and take it to another machine with its accounts, its data and its rules.

## What you get

A Konae app is a small web app kept in one folder. The folder holds the pages, the database, the app's accounts, and its files.

## How the pieces fit

A page uses [Server Actions](./server-actions.md) to read or change rows. Each Action has a name, inputs, and rules about who can call it. The Kernel applies those rules when an Action runs.

| When you need to | Use | How it fits |
| --- | --- | --- |
| Run code for an HTTP request or cron job | [Functions](./functions.md) | A JavaScript or TypeScript handler can parse input or run several steps. It reads and writes rows through the Server Actions you allow it to call. |
| Let an app user's assistant read their rows | [App MCP](./mcp-app-tools.md) | Expose a chosen authenticated query Action as a read-only MCP tool. The query runs as the signed-in app user. |
| Issue an invoice or certificate as a private PDF | [Documents](./documents.md) | A mutation freezes the row values for the PDF. A query decides who can download it. |
| Accept an upload from someone using the app | [Files](./guides/upload-files.md) | The page uploads to the app's file store and can save the returned file ID in a row with an Action. |
| Receive files from a scanner or another FTPS client | [FTPS](./ftps.md) | The installation's TLS listener accepts uploads at destinations the app declares and stores the files in the app's file store. |
| Keep each new version a source sends for the same path | [File intake](./file-intake.md) | The app stores each accepted version and can run a named mutation once per version. A legacy FTPS binding or a local test supplies the file. |

The [owner's MCP](./mcp-tools.md) manages the project and publishes it. App MCP exposes the app's chosen queries to its users.

[What Konae offers](./what-konae-offers.md) shows the paths between callers, Actions, and data, with examples for each choice.

## Make an app

Both ways to make an app end up with the same folder.

- **In the editor.** Describe the app in plain words. A build agent writes the files, and you press Deploy.
- **In a folder.** Write the files yourself with the `konae` CLI, run them on your machine, and publish them.

The editor and the server run the same checks on the app, and refuse a broken app with the same sentence. An app that passes in the editor also runs on another machine.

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

Both paths end at the same app folder. The editor's Validation Gate checks a change before you apply it. The Kernel checks the app again at every publish, and again when it starts the folder on another machine.

## Five words to know

- **Konae** is the platform: the editor, the build agent, the owner accounts and the project list.
- **The Kernel** is the server that runs apps. Konae has one inside, and the `kernel` binary runs an app folder with no Konae around it.
- **The [app folder](./architecture.md#the-app-folder)** is the app: `konae.json`, the sources in `app/`, the built pages in `dist/` and the data in `data/`.
- **The [Capsule](./capsule.md)** is the part you edit, `app/`: pages, scripts, `schema.sql` and `actions.json`.
- **A [Server Action](./server-actions.md)** is how a page reads or writes the database. It is a named SQL statement in `actions.json`. The page sends the name and the input, and the SQL stays on the server.

[Concepts](./concepts.md) has the rest of the words.

## Start

Pick the path that fits you. You can switch later, because both work on the same files.

- [Make your first app in the editor](./guides/first-app-from-the-editor.md). No code. You need an API key from Anthropic, OpenAI or OpenRouter for the build agent.
- [Make your first app with the CLI](./guides/edit-files-with-the-cli.md). You write the files and publish from a terminal.

To run Konae yourself, start with the repository's [README](../README.md#run-it-locally), then [Operate an installation](./operate.md).

## Check that it works

A green button is not proof. Check the app the way a user meets it:

1. Open the Deployment URL.
2. Use one feature that reads or writes a row. That calls a Server Action on the Kernel.
3. Over MCP, read the project back with `project_inspect`.

After any write through MCP or the editor, read the result back through the same door before you retry or tell anyone it worked. The `rules` topic of `platform_guide` lists the read-back for each write tool. When you are checking a contract, run `konae conform` against `action-contract.json`.

## Take it elsewhere

Export the app folder with its data. Run it on the `kernel` binary, or import it into another Konae. The export carries the app's accounts, data and rules, and leaves the owner behind. [Take the app elsewhere](./guides/take-the-app-elsewhere.md) shows both.

## For agents

An agent that connects over MCP calls `platform_describe` and `projects_list` first. Then it reads the `rules` and `pieces` topics of `platform_guide`. [MCP tools and guide topics](./mcp-tools.md) lists every topic. The docs site publishes `llms.txt`, which links to the markdown of each page.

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

# What Konae offers

Every Konae app starts as pages, a database and accounts. Everything else is a piece you add when the app needs it. This page shows each piece, what it is for and when to pick it.

## The map

```mermaid
flowchart LR
  subgraph who["Who reaches the app"]
    B["A browser<br/>visitor or app user"]
    S["Another service<br/>a webhook, a script"]
    D["A device<br/>camera, meter, scanner"]
    M["An MCP client<br/>an app user's agent"]
  end
  subgraph app["The app, on the Kernel"]
    SA["Server Actions<br/>named SQL"]
    FN["Functions<br/>TypeScript code"]
    DB[("Database, accounts, files")]
  end
  subgraph out["What the app sends out"]
    E["Email notices"]
    C["Calls to other services"]
    P["PDF documents"]
  end
  B -->|"miniapp.actions.call"| SA
  B -->|"miniapp.files"| DB
  B -->|"/api/..."| FN
  S -->|"HTTP route on an action"| SA
  S -->|"/api/..."| FN
  D -->|"FTPS"| DB
  M -->|"App MCP, read-only"| SA
  FN -->|"allowlisted actions"| SA
  SA --> DB
  SA -.->|"notify"| E
  SA -.->|"kind: call"| C
  SA -.->|"issue"| P
```

Server Actions sit in the middle. Almost every path to the rows goes through one, including the paths from Functions and from MCP clients. That is why the rules in `actions.json` hold whoever calls: a browser, a service, a device or an agent.

## The base: Server Actions

A Server Action is one SQL statement with a name. The page sends the name and an input, and the Kernel checks who is calling before it runs the statement. Most apps need nothing else.

```json
"tasks.add": {
  "kind": "mutation",
  "access": "authenticated",
  "statement": "INSERT INTO tasks (user_id, title, created_at) VALUES (?1, ?2, ?3)",
  "bindings": [
    { "source": "actor", "field": "id" },
    { "source": "input", "key": "title", "type": "string", "maxLength": 200 },
    { "source": "kernel", "field": "now" }
  ]
}
```

```js
await miniapp.actions.call("tasks.add", { title: "Buy bread" });
```

The `actor` binding fills `?1` with the signed-in user's ID, so a user can only write their own rows. The Validation Gate checks the statement against `schema.sql` before you apply it, and the editor preview runs it. See [Server Actions](./server-actions.md).

Small additions to an action cover the common needs, with no code:

| You need | Add to the action | Example |
| --- | --- | --- |
| A clear refusal when a write changes nothing | `guard` | "That address is already on the list." |
| An email when a row changes | `notify` | Tell the owner about each new signup |
| A write on a timer | `schedule` | Mark overdue tasks every 15 minutes |
| Another service sends data in | `http` | A status webhook from a monitoring tool |
| The app calls another service | `kind: call` | Post an alert to another app |
| The owner counts an event | `signal` | Count downloads |

## Server Actions or Functions

A Function is TypeScript the Kernel runs for an HTTP request or a cron job. It exists for logic that one SQL statement cannot express. A Function still cannot touch the database directly. It calls the Server Actions its declaration allows, and the Kernel checks each call as if the page had made it.

```mermaid
flowchart TB
  Q1{"Is the work one SQL statement<br/>per call?"}
  Q1 -->|"yes"| SA["Server Action"]
  Q1 -->|"no"| Q2{"Do you need to parse a payload,<br/>loop, branch or use an npm package<br/>between the request and the rows?"}
  Q2 -->|"yes"| FN["Function that calls<br/>Server Actions"]
  Q2 -->|"no"| Q3{"Can the page call<br/>two actions in a row?"}
  Q3 -->|"yes"| SA2["Two Server Actions"]
  Q3 -->|"no"| FN
```

Start with a Server Action. Reach for a Function only when you need code between the request and the rows.

| | Server Action | Function |
| --- | --- | --- |
| What you write | One SQL statement in `actions.json` | A TypeScript handler in `app/functions/` |
| Who calls it | The page, an HTTP route, the timer, an MCP client | An HTTP request to its mount, or a cron job |
| Reaches the database | Directly, with its one statement | Only through allowlisted Server Actions |
| Checked before Apply | Yes, against `schema.sql` | Its declaration. The build checks its bundle |
| Runs in the editor preview | Yes | No. Use `konae dev` or a Deployment |
| Status | Stable | Experimental. The operator must set up a runner |

A Function cannot send email, record a Signal, issue a document or make an outgoing call. The actions it calls cannot declare those either. Keep those effects in Server Actions that the page or the timer calls.

### Example: import a list of tasks

One SQL statement cannot split a pasted list into rows. A Function can, and it still writes each row through `tasks.add`.

```json
{
  "version": 1,
  "functions": {
    "import": {
      "entry": "functions/import.ts",
      "mount": "/api/import",
      "methods": ["POST"],
      "access": "authenticated",
      "actions": ["tasks.add"]
    }
  }
}
```

```ts
export async function handle(request, context) {
  const lines = (await request.text()).split("\n").map((line) => line.trim()).filter(Boolean);
  for (const title of lines) await context.actions.call("tasks.add", { title });
  return Response.json({ added: lines.length });
}
```

The Kernel fixes the caller before the handler runs, so `tasks.add` binds the same user the session names. The handler cannot pass another user's ID. A POST to a Function that calls actions needs an `Idempotency-Key` header, so a retry does not add the rows twice. See [Server functions](./functions.md).

## Run work on a timer: schedule or cron

Both run without anyone calling the app. Pick by what the work is.

| | `schedule` on a mutation | `crons.json` and a Function |
| --- | --- | --- |
| Runs | One SQL mutation that takes no input | A Function with `"access": "scheduled"` |
| When | `{ "every": "15m" }`, or `{ "daily": "02:00" }` in UTC | A cron expression such as `0 8 * * 1-5` |
| Use it for | Expire sessions, mark overdue rows, clean up | Work that needs code, or a calendar a fixed interval cannot express |

```json
"tasks.mark_overdue": {
  "kind": "mutation",
  "access": "authenticated",
  "schedule": { "every": "15m" },
  "statement": "UPDATE tasks SET overdue = 1 WHERE overdue = 0 AND due_at <= ?1",
  "bindings": [{ "source": "kernel", "field": "now" }]
}
```

```json
{ "version": 1, "crons": { "weekday-cleanup": { "cron": "0 8 * * 1-5", "function": "cleanup" } } }
```

Prefer `schedule`. It needs no runner and the Gate checks its statement. See [Run work on a schedule](./guides/run-work-on-a-schedule.md) and [Run a function on a cron schedule](./functions.md#run-a-function-on-a-cron-schedule).

## Get files into the app

Three pieces accept files. They differ in who sends them.

```mermaid
flowchart TB
  Q1{"Who sends the file?"}
  Q1 -->|"a person, from the app's page"| F["Files<br/>miniapp.files"]
  Q1 -->|"a person or a device,<br/>with an FTP or FTPS client"| T["FTP / FTPS<br/>app/ftp.json"]
  Q1 -->|"a source that sends new versions<br/>of the same path, and the app<br/>records each one in a row"| I["File intake<br/>app/file-intake.json"]
```

The three store bytes in the same app file store, so an export carries them all.

| Piece | Who sends | What the app gets | Example |
| --- | --- | --- | --- |
| [Files](./guides/upload-files.md) | A person on the app's page | A file ID the page saves in a row | A profile photo |
| [FTP / FTPS](./ftps.md) | A signed-in app user with a 10-minute credential, or a device with a permanent credential the owner issues | The upload, kept in the app's file store | A meter that uploads a reading file every hour |
| [File intake](./file-intake.md) | A declared source. Today its bytes arrive through a legacy FTPS binding or `konae test intake` | One version per new content, and a mutation that records it in a row | A camera that overwrites `latest.jpg`, where each new image becomes a row |

Use Files unless the sender has no browser. FTP / FTPS destinations receive files from devices and tools. TLS is required by default; an older sender can use FTP when both its destination and the installation allow it. File intake exists when each new version of a file must become a row, exactly once, even after a crash or a retry.

## Send things out of the app

| You need | Use | Example |
| --- | --- | --- |
| An email when a row changes | `notify` on the mutation | "New on the waitlist" to the owner |
| A request to another service | An action of `kind: call` | Post an incident to another app's webhook |
| A PDF that a row freezes | [Documents](./documents.md), an `issue` on a mutation | An invoice the customer downloads, and nobody else can |
| An app user's agent reads their rows | [App MCP](./mcp-app-tools.md), an `mcp` declaration on an authenticated query | A user asks their assistant "what are my open tasks?" |

App MCP is read-only and works per app user. The agent signs in as that user and sees only the rows the query's `actor` binding allows. The owner's MCP on `/mcp` is a different door. It manages the app and is never for the app's users.

## Turn a piece on

Each piece beyond pages and Server Actions belongs to a module the owner turns on: `actions`, `auth`, `files`, `http`, `calls`, `functions`, `documents`, `file-intake`, `mcp` and others. Both the Gate and the Kernel refuse an app that uses a module that is off. Turn one on in App settings under Modules, or with `module_set`, then read it back with `modules_read`. See [Manage app modules](./guides/manage-modules.md).

Every piece on this page travels in the app folder. An export carries its declarations, its rows and its files, and another Kernel runs them the same way. Signing secrets and FTPS credentials stay behind, and API keys arrive revoked. The owner sets or issues them again on the new installation.

## Read next

- [Pick the smallest piece](./pieces.md), the full table of needs and pieces
- [Server Actions](./server-actions.md)
- [Server functions](./functions.md)
- [Preview and Deployment differences](./divergences.md)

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
    FN["Functions<br/>JavaScript or TypeScript"]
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
  D -->|"FTP / FTPS"| DB
  M -->|"App MCP, read-only"| SA
  FN -->|"allowlisted actions"| SA
  SA --> DB
  SA -.->|"notify"| E
  SA -.->|"kind: call"| C
  SA -.->|"issue"| P
```

The Kernel checks the rules in `actions.json` whenever it runs a Server Action. Those checks apply to Action calls from pages, HTTP routes, Functions and App MCP. The file store checks upload credentials and file access separately.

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

A Function is JavaScript or TypeScript that the Kernel runs for an HTTP request, a cron job or a File intake delivery. Use one when you need to parse input, use an npm package or run several Actions in one transaction. The Kernel applies each Action's rules to the caller the Function represents.

```mermaid
flowchart TB
  Q1{"Is the work one SQL statement<br/>per call?"}
  Q1 -->|"yes"| SA["Server Action"]
  Q1 -->|"no"| Q2{"Do you need to parse a payload,<br/>loop, branch or use an npm package<br/>between the request and the rows?"}
  Q2 -->|"yes"| FN["Function that calls<br/>Server Actions"]
  Q2 -->|"no"| Q3{"Must several writes<br/>commit together?"}
  Q3 -->|"yes"| FN
  Q3 -->|"no"| SA2["Two Server Actions"]
```

A device upload or incoming email can trigger a [File intake Function](./file-intake.md#process-a-version-with-a-function). The Function can scan the accepted file and record the result through an Action. In an HTTP Function, a successful `files.save` persists independently of later SQL changes. Use its idempotency key if the handler may retry.

| | Server Action | Function |
| --- | --- | --- |
| What you write | One SQL statement per query or mutation in `actions.json` | A JavaScript or TypeScript handler in `app/functions/` |
| Who calls it | The page, an HTTP route, the timer, an MCP client | An HTTP request to its mount, a cron job or a File intake consumer |
| Reaches the database | Directly, with its one statement | Only through allowlisted Server Actions |
| Checked before Apply | Yes, against `schema.sql` | Its declaration. A local build also type-checks TypeScript handlers and their imports |
| Runs in the editor preview | Yes | No. Use `konae dev` or a Deployment |
| Status | Stable | Experimental. The operator must set up a runner |

A Function cannot send email, record a Signal, issue a document or make an outgoing call. The actions it calls cannot declare those either. Keep those effects in Server Actions that the page or the timer calls.

### Example: import a list of tasks

Turn on `functions`, `auth` and `actions`. Save this declaration as `app/functions.json` in an app without Functions. The handler splits a pasted list into titles and calls `tasks.add` for each one.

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

Save the handler as `app/functions/import.ts`.

```ts
import type { FunctionContext } from "konae:functions";
import { actions } from "konae:actions";

export async function handle(request: Request, context: FunctionContext<"import">) {
	const titles = (await request.text()).split("\n").map((line) => line.trim()).filter(Boolean);
	if (titles.some((title) => title.length > 200)) {
		return Response.json({ error: "title_too_long" }, { status: 400 });
	}
	const client = actions(context);
	for (const title of titles) {
		await client.call("tasks.add", { title });
	}
	return Response.json({ added: titles.length });
}
```

The Kernel binds `tasks.add` to the signed-in user and commits the rows together after a successful response. Send an `Idempotency-Key` with the POST. If you lose the response, repeat the same request with the same key. If the rows committed, the Kernel answers `409 idempotency_replay`. [Function transactions and retries](./functions.md#what-each-await-guarantees)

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
| [File intake](./file-intake.md) | A declared source such as an IMAP mailbox | Each new version can run a mutation or a Function | Read the text of each PDF attached to an email |

Use Files for uploads from an app page. FTP / FTPS destinations receive files from devices and tools. The destination requires TLS by default. A sender can use plain FTP when both its destination and the installation allow it. Use File intake when the app needs to keep and process each new version. To receive mail directly, [set up SMTP](./guides/receive-email-smtp.md). To read attachments from an existing mailbox, [connect it over IMAP](./file-intake.md#receive-email-attachments).

## Search rows and read text from files

| You need | Use | Example |
| --- | --- | --- |
| Find words in app rows | [Search app data](./guides/search-app-data.md) | Find a note by its title or body |
| Read text from a PDF or image | [OCR](./guides/extract-text-from-files.md) in a Function | Extract the text of a scanned receipt |
| List public pages in web search engines | [Search listing](./guides/manage-modules.md#configure-search-listing) | Add article pages to the app's sitemap |

## Send things out of the app

| You need | Use | Example |
| --- | --- | --- |
| An email when a row changes | `notify` on the mutation | "New on the waitlist" to the owner |
| A request to another service | An action of `kind: call` | Post an incident to another app's webhook |
| A PDF that a row freezes | [Documents](./documents.md), an `issue` on a mutation | An invoice the customer downloads, and nobody else can |
| An app user's agent reads their rows | [App MCP](./mcp-app-tools.md), an `mcp` declaration on an authenticated query | A user asks their assistant "what are my open tasks?" |

App MCP is read-only and works per app user. The agent signs in as that user and sees only the rows the query's `actor` binding allows. The owner's MCP on `/mcp` is a different door. It manages the app and is never for the app's users.

## Turn a piece on

Server Actions use `actions` and app accounts use `auth`. Other pieces such as Files, Documents and App MCP have their own modules. In a local folder, set modules in `konae.json`. On a published app, use **App settings > Modules** or call `module_set` and read it back with `modules_read`. A cron declaration enables Functions and the Actions it needs at publish. FTP / FTPS has its own destination declaration and listener settings. [Manage app modules](./guides/manage-modules.md)

Every piece on this page travels in the app folder. An export carries its declarations, its rows and its files, and another Kernel runs them the same way. Signing secrets and FTPS credentials stay behind, and API keys arrive revoked. The owner sets or issues them again on the new installation.

## Read next

- [Pick the smallest piece](./pieces.md), the full table of needs and pieces
- [Server Actions](./server-actions.md)
- [Server functions](./functions.md)
- [Preview and Deployment differences](./divergences.md)

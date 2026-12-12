# What Konae offers

Start with the task you want the app to perform. A packing list can save one item with a Server Action. To import a pasted list in one transaction, add a Function.

## The map

```mermaid
flowchart TB
  P["App page"] -->|Add one item| A["Server Action<br/>tasks.add"]
  P -->|Paste a list| F["Function<br/>Split the lines"]
  F -->|Once per item| A
  A -->|Insert a row| D[("Tasks table")]
```

Both paths use the same Server Action. The Kernel checks who called it and binds the caller's ID to each new row. The example below uses an account for each person.

| I need to | Start with |
| --- | --- |
| Save one item or import a list | [Server Actions or Functions](#server-actions-or-functions) |
| Repeat a task | [Schedules and cron](#run-work-on-a-timer-schedule-or-cron) |
| Accept uploads from a page, device or mailbox | [File uploads](#get-files-into-the-app) |
| Find a row or read a scanned file | [Search and OCR](#search-rows-and-read-text-from-files) |
| Receive a webhook | [HTTP routes](./guides/receive-a-webhook.md) |
| Send email, call a service, issue a PDF or share a query | [Outgoing requests and results](#send-things-out-of-the-app) |

## The base: Server Actions

A page calls a Server Action by name. For a query or mutation, the Kernel checks access and runs one SQL statement.

For this example, define a `tasks` table with `user_id`, `title` and `created_at` columns in `app/schema.sql`. Add the following entry to the `actions` object in `app/actions.json`.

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

After the user signs in, call the action from the page.

```js
await miniapp.actions.call("tasks.add", { title: "Tent" });
```

The `actor` binding fills `?1` with the signed-in user's ID, so a user can only write their own rows. The Validation Gate checks the statement against `schema.sql` before you apply it, and the editor preview runs it. See [Server Actions](./server-actions.md).

For other tasks, choose the action kind or setting that matches the work.

| You need | Declaration | Example |
| --- | --- | --- |
| A clear refusal when a write changes nothing | `guard` | "That address is already on the list." |
| An email when a row changes | `notify` | Tell the owner about each new signup |
| A write on a timer | `schedule` | Mark overdue tasks every 15 minutes |
| Another service sends data in | `http` | A status webhook from a monitoring tool |
| The app calls another service | `kind: call` | Post an alert to another app |
| The owner counts an event | `signal` | Count downloads |

## Server Actions or Functions

The Kernel runs a Function written in JavaScript or TypeScript for an HTTP request, a cron job or a File intake delivery. It checks each allowed Action against the identity the Function represents.

```mermaid
flowchart TB
  Q["Does the server need code<br/>to process the input?"]
  Q -->|Yes| F["Function"]
  Q -->|No| T["Must several writes<br/>commit together?"]
  T -->|Yes| F
  T -->|No| A["Server Actions"]
```

Use a Server Action for each independent query or mutation. Use a Function if the server must parse the request, branch, use an npm package or commit several writes together.

A device upload or incoming email can trigger a [File intake Function](./file-intake.md#process-a-version-with-a-function). In an HTTP Function, a successful `files.save` persists independently of later SQL changes. Use its idempotency key if the handler may retry.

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

Choose how the file will arrive.

```mermaid
flowchart TB
  P["App page"] --> F["Files"]
  D["FTP client"] --> T["FTP / FTPS"]
  M["New versions"] --> I["File intake"]
  F & T & I --> S[("App file store")]
```

Use Files on an app page, an FTP or FTPS destination for a transfer client, and File intake to process each new version. All three save files in the app's file store. An export with data carries those files.

| Piece | Who sends | What the app gets | Example |
| --- | --- | --- | --- |
| [Files](./guides/upload-files.md) | A person on the app's page | A file ID the page saves in a row | A profile photo |
| [FTP / FTPS](./ftps.md) | A signed-in app user with a 10-minute credential, or a device with a permanent credential the owner issues | The upload, kept in the app's file store | A meter that uploads a reading file every hour |
| [File intake](./file-intake.md) | A declared source such as an IMAP mailbox | Each new version can run a mutation or a Function | Read the text of each PDF attached to an email |

FTP destinations require TLS by default. A sender can use plain FTP when both its destination and the installation allow it. To receive mail directly, [set up SMTP](./guides/receive-email-smtp.md). To read attachments from an existing mailbox, [connect it over IMAP](./file-intake.md#receive-email-attachments).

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
| A PDF that preserves the values at issue time | [Documents](./documents.md), an `issue` on a mutation | An invoice the customer downloads, and nobody else can |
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

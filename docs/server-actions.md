# Server Actions

A Server Action is a named SQL statement declared in `actions.json`, and the only way a published app reaches its database. The page sends the name and an input. The SQL stays on the Kernel.

Start here for any read or write. Small declarations on an action add a guard, an email, a timer, a webhook route or an outgoing call. Use a [server function](./functions.md) when you need code between the request and the rows, or when several Actions must commit together. [Server Actions or Functions](./what-konae-offers.md#server-actions-or-functions) shows how to choose. A function can call the Server Actions its allowlist names. The Kernel still checks each action's access and bindings, and the function cannot run SQL of its own.

## What happens on a call

```mermaid
sequenceDiagram
  participant P as Page in the browser
  participant K as Kernel on the app's host
  participant D as The app's database
  P->>K: miniapp.actions.call("items.create", { title })
  Note over P,K: The host names the Deployment.<br/>The session cookie or API key names the Runtime Actor.
  K->>K: Check the input types, the action's access and the rate limits
  alt a check fails
    K-->>P: Refusal with a code and a sentence
  else every check passes
    K->>D: Run the action's one prepared statement with its bindings
    D-->>K: Rows, or changes and lastInsertId
    Note over P,D: A mutation that changed a row queues its notice and records its Signal.<br/>A mutation that changed no row answers its guard as a refusal.
    K-->>P: The result
  end
```

The page sends a name and an input, never SQL. The Kernel decides which app and which actor from the request itself, checks the input against the bindings and the actor against the action's access, and only then runs the statement `actions.json` declares. What a mutation declares besides its statement, `guard`, `notify` and `signal`, runs on the Kernel after the statement.

## Shape

This file declares one query and one mutation. It is the example the `actions` topic of `platform_guide` gives, as a file.

```json
{
  "version": 1,
  "actions": {
    "items.list": {
      "kind": "query",
      "access": "authenticated",
      "statement": "SELECT id,title FROM items WHERE user_id=?1 LIMIT 50",
      "bindings": [{ "source": "actor", "field": "id" }]
    },
    "items.create": {
      "kind": "mutation",
      "access": "authenticated",
      "statement": "INSERT INTO items(title,user_id) VALUES(?1,?2)",
      "bindings": [
        { "source": "input", "key": "title", "type": "string", "maxLength": 200 },
        { "source": "actor", "field": "id" }
      ]
    }
  }
}
```

Bindings fill `?1`, `?2` and so on, in order. A binding takes its value from one of three sources.

| Source | Fields | Value |
| --- | --- | --- |
| `input` | `key`, `type`, `maxLength`, `nullable` | What the caller sent. `nullable: true` binds an omitted value or an explicit null as SQL NULL. |
| `actor` | `field` of `id` | The app user's ID or the API key's ID. A call without one, such as a visitor's, is refused with `This action requires an authenticated actor.`, and a schedule's run binds null. Roles live in the app's own tables. See [Accounts and access](./accounts-and-access.md). |
| `kernel` | `field` of `now` | The time of the call. |

A fourth form, `{ "source": "literal", "value": ... }`, binds a constant string, number or null.

## Kinds

| Kind | Runs | Keys it takes |
| --- | --- | --- |
| `query` | One `SELECT` | `kind`, `access`, `statement`, `bindings`, `http`, `page`, `mcp`, `search` |
| `mutation` | One `INSERT`, `UPDATE`, `DELETE` or `REPLACE` | `kind`, `access`, `statement`, `bindings`, `http`, plus `signal`, `guard`, `notify`, `schedule` and `issue` |
| `signal` | No SQL. It records a Signal. | `kind`, `access`, `bindings`, `signal` |
| `call` | No SQL. The Kernel sends an HTTP request. | `kind`, `access`, `bindings`, `url`, `method`, `body`, `headers`, `auth`, `then` |

A key the kind does not take is refused. A misspelled `notfy` does not pass and do nothing.

Three keys have their own pages. `page` on an anonymous query answers a page path, as [Routes and calls](./reference/routes-and-calls.md#page-paths) shows. `mcp` on an authenticated query lets an app user's MCP client read it, as [App MCP tools](./mcp-app-tools.md) shows. `issue` on a mutation freezes a row into a PDF, as [Issue a PDF document](./documents.md) shows.

## Statement rules

- An action runs one statement. A `WITH` clause sits inside the statement, never in front of it.
- A mutation has no `RETURNING`. It answers `{ changes, lastInsertId }`. Read rows with a query.
- A query that reads rows names a top-level `LIMIT`. See [The Gate and the Kernel](./gate-and-kernel.md).
- `CREATE`, `ALTER` and `DROP` are refused. Tables and indexes belong in `schema.sql`, and Konae runs no triggers or views.

## Search text in a table

For a new query, declare an index in `app/search.json` and use `MATCH` in a Server Action. The `search` module maintains these indexes as rows change. See [Search app data](./guides/search-app-data.md).

### Search declared on an individual action

Existing apps can also keep a `search` object on an individual query. The following limits and preview behavior apply to that form.

Declare `search` on a query action. Name a table with `id INTEGER PRIMARY KEY`, up to eight `TEXT` columns and a required string input. The Kernel uses SQLite FTS5 to match that input as a phrase. The match uses whole words and ignores case.

```json
{
  "kind": "query",
  "access": "authenticated",
  "search": { "table": "notes", "columns": ["title", "body"], "input": "terms" },
  "statement": "SELECT id, title FROM notes WHERE owner_id=?1 AND id IN (SELECT value FROM json_each(?2)) ORDER BY id LIMIT 20",
  "bindings": [
    { "source": "actor", "field": "id" },
    { "source": "input", "key": "terms", "type": "string", "maxLength": 256 }
  ]
}
```

In the statement, use the numbered search binding exactly once in the `id IN (SELECT value FROM json_each(?N))` predicate. Keep the conditions that decide which rows the caller can see. Here `owner_id=?1` filters out other people's notes.

The Kernel keeps derived indexes in memory and rebuilds them when the database revision changes. An app folder carries the declaration and the rows. The destination Kernel builds its own index on the first search. Each index can read up to 50,000 rows and 8 MiB of text. A phrase can use up to 1,024 UTF-8 bytes.

The editor validates the declaration and the query. Run searches with `konae dev` or on a Deployment.

## Access

`access` is `anonymous` or `authenticated` for an action a page calls.

- An `anonymous` action is open to a signed-out visitor on a Public Deployment.
- An `authenticated` action needs an app session.
- `scheduled` reserves a query or mutation for [scheduled Functions](./functions.md#run-a-function-on-a-cron-schedule). Such an action has no actor binding, route or external effect.
- `granted` is refused.

On a Private Deployment nothing loads or runs without a signed-in Runtime Actor, apart from an HTTP route that answers its callers.

## guard

A mutation writes its rules into its `WHERE`. When the rule says no, the statement changes no row. A `guard` turns that into a refusal with the app's own sentence.

```json
"waitlist.join": {
  "kind": "mutation",
  "access": "anonymous",
  "guard": "That address is already on the list.",
  "statement": "INSERT INTO waitlist(email,name,source,created_at) VALUES(lower(trim(?1)),?2,?3,?4) ON CONFLICT(email) DO NOTHING",
  "bindings": [
    { "source": "input", "key": "email", "type": "string", "maxLength": 254 },
    { "source": "input", "key": "name", "type": "string", "maxLength": 80 },
    { "source": "input", "key": "source", "type": "string", "maxLength": 80 },
    { "source": "kernel", "field": "now" }
  ]
}
```

The guard is a string of 1 to 200 characters on one line. A refusal is a tool error on the runtime endpoint and a 403 on a route. It counts under `refused` in Usage and records no Signal.

## notify

A mutation may queue one email when its statement changes a row.

```json
"waitlist.join": {
  "kind": "mutation",
  "access": "anonymous",
  "statement": "INSERT INTO waitlist (email, source, joined_at) VALUES (?1, ?2, ?3) ON CONFLICT (email) DO NOTHING",
  "bindings": [
    { "source": "input", "key": "email", "type": "string", "maxLength": 254 },
    { "source": "input", "key": "source", "type": "string", "maxLength": 40 },
    { "source": "kernel", "field": "now" }
  ],
  "notify": {
    "to": "owner",
    "subject": "New on the waitlist from {input.source}",
    "body": "{input.email} joined the waitlist.\nThey came from {input.source}."
  }
}
```

`to` is `owner`, `actor` or `{ "column": "<name>" }`. The Kernel never sends to an address from the input. Templates take `{input.<key>}`, `{actor.id}`, `{kernel.now}`, `{changes.count}` and, in the body, `{changes}`, which lists the columns a `changes` list names. The mutation's answer never depends on the notice.

## schedule

A mutation that takes no input may declare that the Kernel's timer runs it. Work that needs code or a cron expression uses a Function instead. [Run work on a timer](./what-konae-offers.md#run-work-on-a-timer-schedule-or-cron) compares the two.

```json
"notes.surface": {
  "kind": "mutation",
  "access": "authenticated",
  "schedule": { "every": "5m" },
  "statement": "UPDATE notes SET surfaced_at = ?1 WHERE surfaced_at IS NULL AND remind_at <= ?1",
  "bindings": [{ "source": "kernel", "field": "now" }],
  "signal": { "name": "notes.surfaced" }
}
```

`every` takes `5m` to `24h`. `daily` takes a UTC time such as `02:00`. A run has no caller, so an `actor` binding is null and the guard does not apply. Publishing does not run it, and the editor preview has no timer. Nothing is pushed to a page, so a page polls a query.

## signal

A mutation may record a named occurrence for the owner when it changes a row. An action of kind `signal` records one and runs no SQL.

```json
"downloads.opened": {
  "kind": "signal",
  "access": "anonymous",
  "bindings": [{ "source": "input", "key": "fileId", "type": "string", "maxLength": 64 }],
  "signal": { "name": "download.opened", "properties": ["fileId", "actor"] }
}
```

Properties are input keys or `actor`. Only the owner reads Signals, with `signals_read`.

## http

An action declared `anonymous` may answer one method and path on its Deployment host. A query binds `GET` and a mutation binds `POST`.

```json
"status.report": {
  "kind": "mutation",
  "access": "anonymous",
  "http": {
    "method": "POST",
    "path": "/hooks/status",
    "signature": { "header": "X-Starter-Signature", "secret": "status_webhook" }
  },
  "statement": "INSERT INTO status (component, state, detail, updated_at) VALUES (?1, ?2, COALESCE(?3, ''), ?4) ON CONFLICT (component) DO UPDATE SET state = excluded.state, detail = excluded.detail, updated_at = excluded.updated_at WHERE status.state IS NOT excluded.state OR status.detail IS NOT excluded.detail",
  "bindings": [
    { "source": "input", "key": "component", "type": "string", "maxLength": 40 },
    { "source": "input", "key": "state", "type": "string", "maxLength": 12 },
    { "source": "input", "key": "detail", "type": "string", "maxLength": 200, "nullable": true },
    { "source": "kernel", "field": "now" }
  ]
}
```

`callers` lists which proofs the route takes, from `signature`, `key` and `session`. Without it, a signed route takes a signature or a key. An unsigned route on a Private Deployment takes a key or a session. An unsigned route on a Public Deployment answers anyone. A provider's scheme (`hmac-body`, `timestamped`, `svix`) and `fields`, a JSON path per input, take a webhook as GitHub, Shopify, Stripe or Resend send it. An action whose route does not answer anyone answers only there, never through `miniapp.actions.call`.

## kind: call

A call action queues one HTTP request that the Kernel sends from its own process, never from the browser. It answers `{ callId, queued: true }`.

```json
"status.escalate": {
  "kind": "call",
  "access": "authenticated",
  "method": "POST",
  "url": "http://inbox.localhost/hooks/events",
  "bindings": [
    { "source": "input", "key": "eventId", "type": "string", "maxLength": 100 },
    { "source": "input", "key": "severity", "type": "string", "maxLength": 10 },
    { "source": "input", "key": "title", "type": "string", "maxLength": 200 }
  ],
  "body": { "source": { "value": "starter" }, "id": "eventId", "severity": "severity", "title": "title" },
  "auth": { "secret": "inbox_events", "header": "X-Inbox-Signature" },
  "then": {
    "action": "status.escalated",
    "inputs": { "status": "/status", "error": "/body/error" }
  }
}
```

This is a shortened form of `status.escalate` in `examples/showcase/starter/actions.json`, which also passes the component and its time through to the `then` mutation. Each `body` entry is the name of an input or `{ "value": constant }`. `auth` is `{ secret, header? }` or `{ key }`. `then` names a mutation that runs with the answer. A URL is https, or http to an app of this installation, and never a private address. The owner reads the outbox with `calls_read`.

## Limits in short

A project declares at most 100 actions. A statement is at most 20,000 bytes with at most 100 bindings. The [limits page](./limits.md) has the rest, and [Runtime endpoint and action rules](./reference/actions.md) lists every refusal.

## Read next

- [The Gate and the Kernel](./gate-and-kernel.md)
- [Add a Server Action](./guides/add-a-server-action.md)
- [Refuse a write with guard](./guides/refuse-a-write-with-guard.md)
- [Receive a webhook](./guides/receive-a-webhook.md)
- [Pick the smallest piece](./pieces.md)

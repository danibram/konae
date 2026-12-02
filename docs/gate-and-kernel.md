# The Gate and the Kernel

The Validation Gate checks a change in the editor before you apply it. The Kernel checks the candidate when it plans or applies a release. The standalone `kernel` binary checks a new app folder or a changed artifact when it opens the folder.

```mermaid
flowchart TB
  CAP["Capsule<br/>schema.sql and actions.json"]
  CASES[/"Shared case files,<br/>one per rule"/]
  subgraph editor["In the editor"]
    GATE{{"Validation Gate<br/>before Apply"}}
  end
  subgraph anykernel["In the Kernel"]
    PLAN{{"Release validation<br/>when planning and applying"}}
    START{{"Standalone startup<br/>new folder or changed artifact"}}
  end
  CAP --> GATE & PLAN & START
  CASES -.->|"tested on both sides"| GATE & PLAN
  GATE & PLAN & START -->|"a shared rule is broken"| REF["Refusal<br/>code, message and hint"]
```

The shared rules must refuse a broken declaration with the same code and sentence. Each check also has inputs of its own. The Gate can inspect preview rows, and release validation checks the Build Artifact and the destination schema. [Shared rules and coverage gaps](./architecture.md#two-doors-one-set-of-refusals)

## Why two doors

The app has to leave with its rules unchanged. If the editor accepted a statement that a Kernel on another machine refused, the app could not move. Both test suites run shared case files to check that the refusals match. [How the two doors stay the same](#how-the-two-doors-stay-the-same) shows where they live.

## What the Gate checks

The Gate runs three stages.

1. `schema` runs `schema.sql` twice on a fresh database.
2. `actions` parses `actions.json` and prepares every statement against that schema.
3. `preview-rows` runs `schema.sql` on a copy of the preview's own rows and prepares every action against the result.

When all three hold, the editor shows "Validated. Schema, preview rows and actions hold."

The preview keeps its own test rows and only re-runs `schema.sql`, so it never changes a table it already has. When the preview lacks a table or column the schema declares, the Gate reports `PREVIEW_BEHIND`. It names the difference, marks the row checks skipped, and says to try the change on `konae dev` or a Deployment.

## Schema changes at publish

`schema.sql` states what the database should be. At `release_plan` the Kernel loads it into a scratch database, compares its tables, columns and indexes with the live database, and works out the change.

- A new table, column or index applies on its own.
- A dropped table, a dropped column or a retyped column comes back as a plan. The plan lists its statements and what they lose. `release_apply` runs it only with that plan's `confirmSchema`.

A table SQLite cannot change in place is rebuilt in one transaction, following the SQLite page on ALTER TABLE. Every column that still exists keeps its values.

## The LIMIT rule

A query that reads rows names a `LIMIT` at the top level of the statement. This is the same in the editor and on the Kernel that leaves with the app.

```
SELECT id,title FROM items WHERE user_id=?1 LIMIT 50
```

These cases need no `LIMIT`.

- A query with no `FROM`, which returns one row.
- A query whose select list holds only totals (`count`, `sum`, `avg`, `min`, `max`) and has no `GROUP BY`.

These do not satisfy the rule.

- A `LIMIT` inside a subquery, a string or a comment. It does not bound the rows the caller receives.
- `:limit`, `@limit` and `$limit`. They are named parameters, not the clause.
- A `UNION`, `EXCEPT` or `INTERSECT` with no `LIMIT` on the whole result.
- A statement that uses `OVER` and has no `LIMIT`.
- A `GROUP BY` with no `LIMIT`, since the result grows with the data.

The refusal reads `Action <name> <reason> Add a LIMIT. A total (count, sum, avg, min or max) with no GROUP BY does not need one.` The reason is one sentence, such as `reads rows and has no LIMIT.` or `uses OVER, which keeps one result row per stored row, and has no LIMIT.`

## What a refusal looks like

A refused Capsule answers `{ code, message, hint }`. An MCP tool puts it under `structuredContent.error` and keeps the sentence in `content[0].text`. The editor's Gate gives the same code and sentence.

Branch on `code`, never on `message`. A code never changes once released. A sentence may.

`hint.fix` says who clears the refusal.

**capsule.** An edit to the app's files clears it. Change the file the message names and check again.

**owner.** The owner clears it outside the files, with the tool the hint names, such as `secret_set`. No edit clears it.

**operator.** Only the installation can clear it.

The `refusals` topic of `platform_guide` lists every code with its fix.

## What the Gate does not check

The Gate checks the schema and the declarations in `actions.json`, `functions.json` and `crons.json`. It also refuses a Capsule that uses `miniapp.files` while the `files` module is off.

When the app needs the browser SDK, the Gate and the standard build check whether its entry can run. Both refuse when the Capsule has an entry and an `index.html` source, and every served page outside `public/` is a whole document without an app script. The Kernel checks artifact paths, sizes and module use at release.

A page that names a missing file passes `validate_capsule` and fails at build or release. The Gate does not judge a Build Artifact either. The builders refuse a bad reference. See [Named divergences](./divergences.md).

Server functions have their own bundle checks and runtime. The editor preview does not run them. `konae dev` and a Deployment need a configured runner. See [Server functions](./functions.md).

## How the two doors stay the same

This part is for people who change Konae itself.

| Door | Code | When it runs |
| --- | --- | --- |
| Validation Gate | `src/agent/gate.ts`, with the parser in `src/kernel/actions.ts` | Before a change is applied to the project |
| Kernel | `kernel-rs/kernel/src/deployments/validation.rs`, `kernel-rs/kernel/src/actions/` and `kernel-rs/kernel/src/app_folders/folder.rs` | When planning or applying a release and when validating a new or rebuilt app folder |

The schema change lives in `kernel-rs/kernel/src/app_data/schema_change.rs`. The query bound is `src/lib/query-bound.ts` on one side, where `unboundedQueryReason` writes the refusal's reason, and its port in `kernel-rs/kernel/src/actions/sql.rs` on the other (ADR-0004).

Both sides parse the same case files in `kernel-rs/kernel/src`:

- `sql-rule-cases.json`, for statements
- `action-cases.json`, for an action's name, access, kind, bindings and size
- `http-binding-cases.json`, for routes and their callers
- `signal-cases.json`, for Signals
- `guard-cases.json`, for guards
- `signature-cases.json`, for route signatures
- `schedule-cases.json`, for schedules
- `call-cases.json`, for call actions and `connects`

Some rules are tested on one side only, next to the code that owns them. Root-relative paths have TypeScript-only cases. Hostname, path state and schema change have Kernel-only cases.

## Read next

- [Server Actions](./server-actions.md)
- [Limits](./limits.md)
- [Named divergences](./divergences.md)
- [MCP tools and guide topics](./mcp-tools.md)

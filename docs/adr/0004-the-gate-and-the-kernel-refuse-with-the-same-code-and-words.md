# The Gate and the Kernel refuse with the same code and words

Status: accepted.

An exported app must keep the checks that ran in the editor. A refusal must tell the caller whether an edit can fix the problem or somebody with more authority must act.

## Decision

### Two doors, one set of rules

The TypeScript Validation Gate and the Rust Kernel apply shared rules in the same order with the same messages. [Gate and Kernel](../gate-and-kernel.md#what-the-gate-does-not-check) separates declaration checks from preview, build and release checks. Shared rule cases live under `kernel-rs/kernel/src/`; each side also has one-sided case suites. A Kernel unpacked from an export runs the same checks when it starts an app folder.

### A query names its bound

- A query Server Action that reads rows has a `LIMIT` at the top level of its statement. A `LIMIT` inside a subquery, a string or a comment does not count, and neither does a parameter named `:limit`.
- A query with no `FROM` is exempt because it returns one row. So is a query whose select list is only `count`, `sum`, `avg`, `min`, `max`, `total` or `group_concat` with no `GROUP BY`. A `GROUP BY`, an `OVER` window and a compound select still need a top-level `LIMIT`.
- The runtime caps an answer at 1,000 rows and 2 MiB, so a larger `LIMIT` still fails when the action runs.
- The Gate and the Kernel both use `unbounded_query_reason` from `kernel-rs/kernel/src/actions/sql.rs`. [Gate and Kernel](../gate-and-kernel.md#how-the-two-doors-stay-the-same) explains how to rebuild the editor version. The Action Contract records it for each query, so a backend other than this Kernel can be checked against the same app with `konae conform`.
- The Gate does not infer from a column name which rows belong to a person. A shared board and a private journal can both store `user_id`. Personal rows need an actor binding on the read and the write.

### The statement rules

An action is one statement. It may not add a second statement or `RETURNING`, or create a trigger or a view. A `WITH` clause belongs inside the statement. `schema.sql` holds tables and indexes, and refuses triggers and views. Konae runs no triggers or views, and an imported database that holds one is refused. A statement runs under a 2-second deadline that SQLite checks between steps. A `LIKE` or `GLOB` pattern is capped at 500 bytes because one comparison happens inside a single step.

### A refusal is a code, a sentence and a hint

Every refusal of an app's files, from either door, is `{ code, message, hint }`.

- `code` is a lowercase dotted name such as `query.limit-missing` or `route.signature-secret-unset`. It never changes once released. A rule that changes meaning gets a new code.
- `message` is the sentence both doors share.
- `hint.fix` says who fixes it: `capsule` when an edit to the app's files does, `owner` when the owner must act outside them, such as setting a secret, and `operator` when only the installation can. It may name a tool.
- The codes live in one table, `kernel-rs/kernel/src/refusal-codes.json`. The Gate imports it and the Kernel embeds it. Every refusal case carries the code it expects, and a case without a code fails both runners.
- An MCP tool that refuses keeps the sentence in its text and adds `{ code, message, hint }` as structured content. `platform_guide` topic `refusals` renders the table.

The parse errors that come before any rule, such as invalid JSON, and the runtime refusals of a call, such as a missing input, have no code.

### One implementation, in part

The Gate is TypeScript and the Kernel is Rust, held together by the case files. A spike compiled the Kernel's checks of `actions.json` to WebAssembly. They are pure, weigh 178 KB gzipped, and give the Gate's code and sentence on every shared case. The checks that compare actions with the schema need SQLite with an authorizer, which the editor's SQLite lacks, so they stay two implementations. The tag `spike/checks-wasm` preserves the experiment. The editor now runs the shared SQL checks through `src/lib/sql-checks.ts`. It still parses action declarations in `src/kernel/actions.ts`.

## Rejected options

- **Let only the editor refuse.** An exported Kernel would publish what the editor refused, and the app would fail when a caller asked.
- **Infer personal rows from column names.** Guessing would forbid a shared board.
- **Keep sentences and let tools match text.** Every rewording would break the build agent, the editor's footer and `conform`, and a sentence cannot say who fixes it.
- **Numeric codes.** A number tells a person reading a log nothing.
- **Codes only on the Kernel.** The editor would branch on text while the Kernel branched on codes, and the two doors would drift.

## Consequences

- Adding a rule means adding a code to the table and a case to a case file first.
- The owner's SQL in the Data panel is not a Server Action, so the `LIMIT` rule does not apply there. The runtime cap does.
- `instr` and `replace` stay unbounded inside one call, short of a lower value cap. One Deployment runs at most four action statements at once, so one app's slow calls tie up four blocking threads, not the pool.
- An expression in a select list without `AS` gets a key only SQLite would print. The Gate warns and the Kernel does not refuse it.

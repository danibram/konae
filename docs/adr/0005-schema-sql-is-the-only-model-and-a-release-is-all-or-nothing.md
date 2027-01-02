# schema.sql is the only model, and a release is all or nothing

Status: accepted.

The owner and the agent edit the same `schema.sql`. A failed publish must leave the previous actions running against a compatible database.

## Decision

### `schema.sql` states what the database should be

- When the actions module is on, `schema.sql` holds `CREATE TABLE` and `CREATE INDEX` statements. It is the only model of the database.
- At publish and when the `kernel` binary validates a new or rebuilt app folder, the Kernel runs `schema.sql` in a scratch database in memory and compares its tables, columns and indexes with the live database, reading both through SQLite itself. Only statements the Kernel writes from that comparison touch the live file. An app with actions off can omit `schema.sql`. Storage protection may still initialize its database.
- A new table, column or index applies. A table whose definition changed is rebuilt the way SQLite's documentation on `ALTER TABLE` describes, in one transaction.
- A dropped table, a dropped column and a column whose type changed lose something. `release_plan` names what is lost, with row and value counts, and returns a confirmation that is a digest of the statements. The change applies only with that confirmation, so a confirmation fits only the plan it was given for. A rename reads as a drop and an add.
- `actions.d.ts` is generated from the Action Contract, so `miniapp.actions.call` is typed by action name, input and returned columns.

### A release is all or nothing

A publish uploads and stages first. When it changes the schema, the Kernel prepares a copy of the database. It activates the staged database and artifacts under the publication guards and confirms the release before replacing the live Deployment. A failure before confirmation triggers rollback. Protected storage can require recovery after a failed confirmation. A lost reply or a failure during cleanup can leave a confirmed release in place. [Activation and guards](../architecture.md#one-revision-per-request)

### Publication while work is pending

While holding the publication and database switch locks, the Kernel checks the current app before switching releases. A pending or leased [retained Files Function](0009-file-bytes-go-through-one-store-and-the-index-stays-with-the-app.md#retained-files-and-intake) blocks publication. So does an unregistered delivery, except when the live definitions no longer match and the proposed release restores the definitions for every waiting delivery.

For each [background grant](0029-background-work-for-an-app-account.md), the live pending query must return no row. The proposed release must retain both selectors and the authenticated POST Function. The first release to add both selectors has no live query to check. The operator must check the backlog before enabling that grant.

### Local SQLite connections and replacement

- An app database is in WAL mode, and a file that arrives in another mode moves into it the first time a Server Action opens it.
- On local disk a connection uses `synchronous=NORMAL`. A Kernel process crash preserves commits. A host that loses power can lose the last commits before a checkpoint, and the file stays consistent.
- A Server Action borrows a configured connection from a pool in `kernel-rs/kernel/src/app_data/connection.rs`: 8 per database and 64 across the Kernel. Each borrow starts a fresh 2-second deadline and resets the last inserted rowid.
- Queries share the Deployment's lock and run side by side and beside a write. Mutations also take the write lock, so they reach SQLite one at a time. Work that copies, restores or replaces the whole file holds the lock alone and drops every kept connection.
- A kept connection is lent only while its path still names the file it opened. Replacing the file removes the old `-wal` and `-shm` before the rename.

## Rejected options

- **A Drizzle `schema.ts` as the model, with generated migrations.** It needed a subprocess to evaluate the owner's code, a migration history to keep, and a differ that asked a terminal whether a change was a rename. It also gave the person who writes SQL a second file to keep in step. SQLite can compare two databases itself.
- **Expose `schema.sql` and `schema.ts` as two editable files.** Two writable models drift.
- **Guess renames.** The two readings differ in whether the owner's rows survive. The Kernel shows what is lost and asks.
- **Apply the schema change to the live database before the swap.** A failure after it would leave the new schema under the old actions.
- **`synchronous=OFF`.** It is safe only where another store holds the durable copy, and here the disk is the durable copy.
- **WAL with a connection opened per action.** The close of the last connection checkpoints the log, which made a read slower than before. Kept connections are what make WAL faster.

## Consequences

- When actions is on, the editor preview runs `schema.sql` on its own test rows and never changes a table it already has. When its schema lacks a declared table or column, the Gate reports `PREVIEW_BEHIND`, names the difference, and marks preview row checks as skipped. Try such a change on `konae dev` or a published Deployment.
- A local `VACUUM INTO` snapshot reads a consistent image in WAL mode and writes a file in rollback mode. [S3 storage](0018-s3-holds-the-confirmed-sqlite-history.md) confirms writes and recovers databases independently.
- A tool that reads a live database from disk opens it read-write, or reads a copy, because bun's SQLite refuses to open a WAL file read-only once its `-shm` is gone.

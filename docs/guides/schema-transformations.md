# Carry data through schema changes

Keep existing rows when a schema change renames a table or a column, or fills in values. List the SQL steps in `app/schema-transforms.json`.

`app/schema.sql` declares the final schema the app will run. `app/schema-transforms.json` is optional. It gives the Kernel explicit SQL steps for moving existing rows from an older schema to that final schema. The Kernel checks the steps against a staged copy of the real database before it replaces live data.

## Before you start

- **The schema you start from.** Use a folder whose `app/schema.sql` matches the existing database, or a copy of the database in `data/database.sqlite`. `konae pull --data-only` followed by `konae dev --reset` puts the published rows there.
- **The final schema.** It is the current folder's `app/schema.sql`.

## Steps

The example renames a table. The old schema has `todos` and the final schema calls it `tasks`:

```sql
-- Prior app/schema.sql
CREATE TABLE IF NOT EXISTS todos (id INTEGER PRIMARY KEY, title TEXT NOT NULL);
```

```sql
-- Current app/schema.sql
CREATE TABLE IF NOT EXISTS tasks (id INTEGER PRIMARY KEY, title TEXT NOT NULL);
```

1. **Fingerprint the schema you start from.** Use a prior source folder, or add `--data` to read the existing database.

    ```sh
    bun run konae -- schema fingerprint --dir /path/to/prior-app
    bun run konae -- schema fingerprint --dir /path/to/current-app --data
    ```

2. **Fingerprint the final schema.**

    ```sh
    bun run konae -- schema fingerprint --dir /path/to/candidate-app
    ```

3. **Write the transition.** It states the rename directly, so SQLite keeps the rows and their values.

    ```json
    {
      "version": 1,
      "transitions": [
        {
          "id": "todos-to-tasks",
          "predecessor": null,
          "before": "<fingerprint of the prior schema or observed database>",
          "after": "<fingerprint of the final schema>",
          "maxRows": 1,
          "statements": ["ALTER TABLE todos RENAME TO tasks"]
        }
      ]
    }
    ```

    The angle-bracket values are placeholders, not fingerprints. Replace them with the exact outputs from `schema fingerprint`.
4. **Rehearse it.** `rehearse` checks the sources against a fresh pulled-data snapshot. Pass the confirmation the first refusal prints, if any.

    ```sh
    bun run konae -- rehearse --dir ./my-app [--confirm-schema <snapshot confirmation>]
    ```

5. **Plan against production.**

    ```sh
    bun run konae -- publish --dir ./my-app --plan
    ```

6. **Publish with the production confirmation.**

    ```sh
    bun run konae -- publish --dir ./my-app --confirm-schema <production confirmation>
    ```

    The angle-bracket values are placeholders. Copy the confirmation from the matching rehearsal or production plan. See the [local rehearsal guide](./rehearse-locally.md) for the pull and reset steps.

## Check it worked

- `rehearse` reports its digests with no refusal.
- `publish --plan` lists each transition with the rows it changes and its `maxRows` limit, and the confirmation it needs.
- After publish, call a query on the renamed table and see the old rows with their values.

## Fingerprints

The command starts no app and creates no `.konae/` state. Replace each example path with a folder that contains the named source or database. Without `--data`, the CLI fingerprints `app/schema.sql`. With `--data`, it reads `data/database.sqlite` read-only. `--json` returns the fingerprint and its source. To fingerprint an intermediate schema, put that version's `schema.sql` in a separate source folder and run the same command.

Use fingerprints printed by these commands. Do not type or edit a digest by hand.

- For the first transition, `before` must match the schema the existing database has now. Fingerprint that database with `--data`, or use a prior source folder when you know its `schema.sql` matches the database.
- Each following transition's `before` must equal the previous transition's `after`.
- The last `after` must match the current `app/schema.sql`.

Fingerprints hash sorted SQLite schema definitions with conservative token normalization. The tokenizer ignores whitespace and comments and normalizes recognized identifiers using the existing SQL token rules. It preserves string literal case and ambiguous double-quoted values. A fingerprint does not claim general SQL semantic equivalence.

## The transition chain

The v1 file is a linear chain. Each `id` is unique. Each `predecessor` names the immediately previous transition, with `null` on the first one.

- Once a chain starts, append every schema version in order, including versions that only add a table or column.
- An existing database moves through every intermediate transition in order.
- Keep each applied transition in place, and leave its ID, fingerprints, row limit and statements unchanged. The database journal records the applied definitions alongside the rows. A changed definition or a missing file stops the app until you restore the matching source history.
- To add a chain for a legacy database with no journal, use its observed starting fingerprint.

The Kernel does not guess that a dropped table and a new table are a rename. Write an explicit `ALTER TABLE ... RENAME TO ...` or `ALTER TABLE ... RENAME COLUMN ...` step when existing rows must keep their meaning.

## SQL and data limits

The supported statements are `CREATE TABLE`, `CREATE INDEX`, `ALTER TABLE ... RENAME TO`, `ALTER TABLE ... RENAME COLUMN`, `ALTER TABLE ... ADD COLUMN`, `INSERT` and `UPDATE`.

The v1 validator refuses `CREATE TABLE AS SELECT`, `DROP`, `DELETE`, `REPLACE`, `INSERT OR ROLLBACK`, `UPDATE OR ROLLBACK`, `ON CONFLICT ROLLBACK`, triggers, views, `PRAGMA`, attachments, transaction control, external functions and access to SQLite or Konae's reserved metadata tables. The transformer is not an OS sandbox.

| Limit | Value |
| --- | --- |
| `maxRows` per transition | 1 through 100000. Required even when a transition contains only DDL |
| What counts toward `maxRows` | SQLite `total_changes`, including foreign-key cascade writes. DDL counts as zero, so a DDL-only transition uses the minimum value |
| Time | SQLite's progress handler cancels work after 30 seconds |
| Database size | The app database keeps its 256 MiB quota |

Any transition with `INSERT` or `UPDATE` needs explicit confirmation. The plan binds the confirmation to the transition definitions and the observed change counts.

The Kernel rolls back the whole database transaction if a step fails, a row limit is exceeded, the final schema differs from `schema.sql`, an app action no longer prepares, or foreign-key checks fail.

The editor Gate checks the document shape and supported SQL before Apply. The Kernel repeats those checks against the real database and validates the resulting actions and foreign keys on the staged copy. Review the plan for the target database before confirming it.

## Apply against the right database

Each command plans against a different database, so each prints its own confirmation.

| Command | Plans against |
| --- | --- |
| `rehearse` | A fresh pulled-data snapshot. Its confirmation belongs to that snapshot |
| `publish --plan` and `publish` | The current Deployment database and its journal. Use the value from this plan when publishing |
| An import into an existing app | The incoming database, before backup. It then transforms a staged copy before replacing its live data |

Publish applies the transitions to a staged copy of the live database, then swaps it in with the release only after checks pass.

The Kernel keeps the transition journal inside `data/database.sqlite`. Export, copy and restore carry it with the rows.

- A fresh database installs `schema.sql` directly and records each listed transition as `baselineSkipped`. It does not replay those steps against an empty database.
- A folder opened in test mode selects the current candidate schema, actions and transformation file on each start, even when `dist/` did not change. It records history in its own database.
- Live opens keep the released transformation snapshot.
- Publish plans the candidate transformations against the production database's own journal, so test-mode history does not make production skip a step.
- `push` explicitly replaces production data and its journal together, after a backup.

## Read next

- [Rehearse a source change locally](./rehearse-locally.md)
- [Bring existing data](./bring-existing-data.md)
- [The Capsule](../capsule.md)

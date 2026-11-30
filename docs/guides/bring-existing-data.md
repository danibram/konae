# Bring existing data

Load rows and files from another system into the app folder's `data/`, try them on `konae dev`, then send them to the published app with `konae push`.

`push` replaces the published data. Rows are never merged, so `data/` must hold everything the published app should keep.

## Before you start

- **An app folder whose `app/schema.sql` declares the tables.** The rows you load must fit its tables and columns.
- **A login to the installation.** `push` reads it from the folder's `.konae/credentials.json` or `KONAE_MCP_TOKEN`.
- **The rows as SQL.** Write them as `INSERT` statements in a file, such as `./import.sql`.

## Steps

1. **Let the Kernel make the files.** Run `dev` once, then stop it. The Kernel writes `data/database.sqlite` with the tables of `app/schema.sql`, and `data/identity.sqlite` with the accounts tables.

    ```sh
    bun run konae -- dev --dir ./my-app
    ```

2. **Load the rows.** `konae sql` runs the `kernel` binary's `sql` command on `data/database.sqlite`.

    ```sh
    bun run konae -- sql --dir ./my-app --file ./import.sql
    ```

3. **Add the files.** Put each file's bytes in `data/files/<id>.blob` and list it in `data/files/index.json`. [The file index](#the-file-index) gives the fields.
4. **Try it.** Run `dev` again and use the app on its own data. Stop it when you are done.
5. **Decide about accounts.** A local `identity.sqlite` replaces every published account. To keep the published accounts, move `identity.sqlite` out of `data/` now, after the last `dev` run, because `dev` writes a new one. [Accounts](#accounts) explains both cases.
6. **Compare with the published app.** Without `--yes`, `push` prints the rows of each table here against the published rows, and what happens to accounts, files and Usage. It sends nothing.

    ```sh
    bun run konae -- push --dir ./my-app
    ```

7. **Push.** When the numbers are right, send the data.

    ```sh
    bun run konae -- push --dir ./my-app --yes
    ```

## Check it worked

- `push --yes` prints the backup's id. Keep it.
- Open the published app and find a row you loaded.
- To bring the earlier data back, call `database_execute` with `operation` `restore-backup` and that `backupId`.

## What data/ holds

```text
data/
  database.sqlite   the app's tables, as app/schema.sql declares them
  identity.sqlite   the app's accounts; the Kernel writes it
  files/
    index.json      one entry per uploaded file
    <id>.blob       the bytes of each file, named by its id
  usage.sqlite      Usage and Signals; the Kernel writes it
```

`secrets.sqlite` may sit there too. `push` never sends it.

Start from the files `dev` writes rather than writing SQLite files from scratch. `push` and the Kernel check that `identity.sqlite` has an `app_users` table and that the database holds no trigger or view.

## The rows

Keep to the tables and columns of `app/schema.sql`. When the published schema lacks a column that `data/` holds, the import would drop it, and `push` stops with the plan until you confirm it.

## Accounts

A local `identity.sqlite` replaces every published account, even when it holds none. A fresh `dev` writes one with no accounts. Without `identity.sqlite` in `data/`, the published accounts stay. In that case no file in `data/files/index.json` may carry an `ownerId`, because the import checks each owner against the accounts it receives.

Accounts come from the app, not from a table you write. Create them on `konae dev` through sign-up or `kernel invite`, or start from a `konae pull` of the published app, so their ids are the Kernel's own. A row that names its owner keeps that account's id, the value the `actor` binding gives a Server Action.

## The file index

```json
[
  {
    "id": "6f1c2a7e-3b4d-4e5f-8a9b-0c1d2e3f4a5b",
    "name": "menu.pdf",
    "type": "application/pdf",
    "size": 48213,
    "visibility": "public",
    "createdAt": 1794535700000
  }
]
```

- `id` is 36 characters of hexadecimal digits and dashes, such as a UUID, and names the blob.
- `size` is the blob's size in bytes, exactly.
- `visibility` is `public` or `private`.
- `ownerId`, when present, is the id of an account in `identity.sqlite`. Leave it out for a file no account owns.
- `createdAt` is milliseconds since 1970.

Anything in `data/files` that the index does not list stays behind.

## Limits

Each file must fit the installation's per-file limit, and all files together its quota. Those are 2 MiB and 20 MiB unless the operator raised `KONAE_FILE_MAX_BYTES` and `KONAE_FILES_QUOTA_BYTES`. `platform_describe` answers both as `files.maxFileBytes` and `files.quotaBytes`. `push` without `--yes` refuses a file past a limit by name, before anything leaves.

## What push does

With `--yes`, the app goes into maintenance, the import backs up the published data, and the app comes out of maintenance. An app that was in maintenance before `push` stays there. `push` prints the backup's id.

## Read next

- [CLI](../cli.md#push)
- [Upload files](./upload-files.md)
- [Take the app elsewhere](./take-the-app-elsewhere.md)
- [Limits](../limits.md)

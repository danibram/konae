# Rehearse a source change locally

Check a source change against a fresh copy of the published data before you publish it. Rehearsal never changes the Deployment.

## Before you start

- **An app folder that is published.** Its `app/` holds the change you want to check.
- **A login with `--export-data`.** `pull` needs it. [Edit the app's files with the CLI](./edit-files-with-the-cli.md) shows the login.

## Steps

1. **Pull the published data.** `--data-only` refreshes the snapshot and leaves local `app/`, settings and the source baseline as they are.

    ```sh
    bun run konae -- pull --dir ./my-app --data-only
    ```

2. **Reset local data from the snapshot.** Stop any running `dev` process first.

    ```sh
    bun run konae -- dev --dir ./my-app --reset
    ```

3. **Try the change.** Use the app on the local address `dev` prints. To keep working with that local data later, start `dev` without `--reset`.
4. **Rehearse the candidate.** `rehearse` builds the current sources in a scratch folder and imports the snapshot into it.

    ```sh
    bun run konae -- rehearse --dir ./my-app
    ```

    If the candidate schema needs a confirmation, the refusal prints the value to pass on a second run:

    ```sh
    bun run konae -- rehearse --dir ./my-app --confirm-schema <confirmation>
    ```

5. **Plan against the Deployment.** This prepares a plan against the current production rows and applies nothing.

    ```sh
    bun run konae -- publish --dir ./my-app --plan
    ```

6. **Publish.** If the production plan asks for a schema confirmation, pass that plan's value to `publish --confirm-schema`.

    ```sh
    bun run konae -- publish --dir ./my-app
    ```

## Check it worked

- `rehearse` reports candidate and baseline digests and removes its scratch state. It leaves local `data/` unchanged.
- `publish --plan` shows what publish would change, and whether it needs a schema confirmation.
- After publish, `project_inspect` shows the live Deployment. Open its URL and use one feature that reads or writes a row.

## The snapshot

`pull --data-only` stores the snapshot in `.konae/pull/`. It is immutable for a rehearsal. The pull does not replace local `app/`, settings, or source baseline.

## What reset does

Reset takes a lifecycle lock, backs up `data/` and the local call and mail queues, imports the snapshot, then retires unfinished local effects. Its output gives the execution and snapshot IDs, backup path, and retired counts. If it fails, reset restores the saved data and queues.

Reset and CLI replies or schedule runs share `.konae/control.lock`, so they cannot change local state at the same time. Reads remain available. After a crash, check that no control or reset process is running before you remove a stale lock. Direct Kernel operator commands do not use this CLI lock.

## The local Kernel

The local Kernel binds to loopback and uses its own accounts, rows and files.

- Email goes to `.konae/kernel/mail-testbox.jsonl`.
- Call actions are captured without DNS, secret-based authentication, app dispatch or HTTP.
- Schedule timers pause. Run a declared schedule by hand with `konae test schedule`. If the result has `ran: true` and a `notice` or `usage` warning, the mutation committed. Check `konae events` before running it again.
- Google sign-in is refused.
- Browser connections to external origins are blocked.

This does not sandbox npm build scripts or other shell commands.

The events page printed by `dev` has a random control token in its URL fragment. It checks the loopback host and request origin, and requires that token in control requests. The CLI also exposes `konae test status`, `calls`, `reply`, `schedule` and `scenario`. See the [CLI reference](../cli.md#test).

Captured calls show their attempt, response number and retry time. Supply one synthetic HTTP response or transport error with `test reply`, and the Kernel applies its normal retry rules. A continuation marked `interrupted` has an unknown outcome and will not replay after restart. Reset local data and run the workflow again before relying on it.

## Schema confirmations

`rehearse` uses the current sources and a fresh build with the snapshot. It ignores hand-fixed local `data/`. The first schema refusal prints a confirmation for this snapshot's scratch import. The later production plan uses current Deployment rows and may print a different value, so publish with the value from the production plan.

`konae schema fingerprint --dir ./my-app` prints `sha256:<64 lowercase hex characters>` for the schema. Add `--data` to read the local database read-only, or `--json` for structured output. The Kernel command accepts `--schema <path>` or `--database <path>`. Fingerprinting starts no app and creates no `.konae/`.

For explicit rename and data backfill steps, see [schema transformations](./schema-transformations.md).

## Publish never uploads local rows

Publish changes sources and the built artifact against current production rows. It never uploads local rows. `konae push --yes` takes a backup, then replaces published data with local `data/`. Use it only when you intend to replace those rows. [Bring existing data](./bring-existing-data.md) shows it.

## Read next

- [Carry data through schema changes](./schema-transformations.md)
- [Bring existing data](./bring-existing-data.md)
- [CLI reference](../cli.md)

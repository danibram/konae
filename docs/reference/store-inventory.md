# Installation store inventory

Run `inventory` on a data root to check that each store has a recovery policy. This page also says which recovery to run and how a copy pauses writers.

## Run the inventory

```sh
KONAE_DATA_DIR=/mnt/volume/installation /path/to/konae inventory
/path/to/konae inventory --policy
KONAE_DATA_DIR=/mnt/volume/standalone /path/to/kernel inventory
/path/to/kernel inventory --policy
```

Use a read-only view of a stable volume for certification.

The command reads directory entries and file types. It starts no workers and takes no Kernel lock. It opens no SQLite, secret, app file or network connection.

Standard output contains the binary name, version, catalogue version and counts by component. The command exits with a nonzero status on an unknown name, an unexpected type, an unreadable directory or a missing required store. The diagnostic names the path on the operator's machine. Keep those paths local.

In an installation using `KONAE_STORAGE_*`, the Kernel classifies `.s3-sqlite-cache-v1/` as a disposable tree. It can contain sensitive SQLite images. A successful inventory does not verify their contents or the remote heads. A sleeping app can legitimately have no SQLite images in its working folder.

In [disk-async mode](../disk-async.md), the inventory covers the data volume. The authority directory is outside it, so protect and check that directory separately.

### The policy matrix

`--policy` prints the matrix for the binary even when the volume is unavailable. Each row gives the scope, component name, writer, required or optional presence, capture rule, restore treatment and test group.

- A `dir:` row names the scope to inspect next.
- A `tree` row assigns the whole directory to one writer, such as the app's artifact or transfer scratch. The inventory does not inspect those contents.
- An `external` row describes a dependency the operator checks separately.

A successful count certifies classification. The operator still verifies the manifest, object bytes, access rules and recovery of the selected point.

## Which operation to run

```mermaid
flowchart TB
  A{"What do you need?"} -->|Move one app| E["Export with data<br/>and import"]
  A -->|Recover this installation| B{"What survived?"}
  B -->|Only a copy| C["Restore from<br/>the copy"]
  B -->|Live S3 history| D{"Which state?"}
  D -->|Latest| F["Start on an<br/>empty volume"]
  D -->|Earlier| G["Restore a point<br/>or an older copy"]
```

An owner [exports one app](../guides/take-the-app-elsewhere.md) to move it. An operator can recover the latest confirmed state from synchronous S3 storage after a disk loss. If a mistaken change already reached S3, restarting brings it back too. Choose an earlier point instead. For an experimental disk replica, follow [disk recovery](../disk-async.md).

| What the operator needs | Operation and destination | What happens to access |
| --- | --- | --- |
| Recover the latest confirmed state after disk loss with `KONAE_STORAGE_*` | Start the matching server binary on an empty data root with the same bucket and secret. Rebuild any pending publications from their published sources. | App accounts, their rules and private files survive. Check access by signing in again. |
| Recover a local installation from a copy | Restore the directory or S3 copy into an empty data root. A Konae copy carries owner accounts and projects as well as app folders. | Restore signs out users and owners, drops agent credentials and open links, ends pending mail and applies the copy target's revocation record. The copy carries per-app secrets. |
| Undo a change in one app or the whole installation with [one folder per app](../adr/0027-each-app-has-one-folder-in-the-bucket.md) | [Verify and restore a point](../operate.md#restore-an-earlier-point). Use `--app` to limit the restore to one app. The point includes the published build. | The selected users sign in again. Later suspensions and revocations still apply. |
| Rewind an installation from an [earlier S3 copy](../operate.md#restore-an-earlier-s3-copy) | Stop the server and restore the selected copy as new versions of its existing S3 heads. Rebuild any publications that are waiting for their artifacts. | The Kernel reconciles revocations before installing the copy. Apps created after the cut stay unavailable. |
| Move one published app to another installation | Export the app folder and import its sources and selected data parts. The destination runs the same rules and has its own installation metadata. | The portable identity file carries accounts. Imported session tokens and API keys grant no access. The destination supplies secrets. Import into an existing app preserves its current access under the import rules. |
| Rewind one app to a signed split v3 point | [Verify the point in isolation](../operate.md#verify-one-app-while-other-apps-run). Use [live restore](../operate.md#restore-one-running-app) for an eligible app on the same publication, or [stop the Kernel](../operate.md#restore-one-app-from-a-split-v3-copy) for the offline procedure. | The selected app loses later changes. Restore applies revocations and signs out its users. Other apps keep their data. |
| Undo a change using an app backup | Use the Data panel or `database_execute` with `list-backups` and `restore-backup`. The record names its database snapshot or the data and sources it holds. Restore first saves the state it replaces. | An internal restore keeps the app on its installation. Compound restores preserve current sessions and keys according to the import rules. |

A directory that holds a single exported app cannot show whether root databases or their owners are present.

The profiles treat a few stores and keys in their own way:

- Both profiles recognize the optional `mail-key`. Standalone `kernel` startup and app commands such as `kernel import` create or reuse this file, also on a Konae volume. The operator keeps the file private. Installation copies and app exports omit it.
- The `konae` server uses `KONAE_MAIL_SECRET` or its setup key to seal mail.
- Both profiles recognize `konae.sqlite` for internal installation records. Konae adds owner, project and conversation tables to that database. Startup retains the old root databases after [consolidation](../operate.md#upgrade-the-internal-database).
- Both profiles expire open Google flows and keep the app's configured Google client in `data/secrets.sqlite`.

See [Export and import](./export-and-import.md) and the [installation storage and restore instructions](../operate.md#installation-storage-in-s3).

## How a copy admits writers

For enrolled apps the Kernel uses the catalog and captures the four confirmed heads under an app barrier. It validates their immutable histories after releasing that barrier. A split v3 installation manifest signs the exact app point mapping in `.konae/copy-v3-app-points.json`. This file belongs to the copy repository. The local SQLite cache is excluded.

For the local snapshot path, both servers hold a shared permit through the HTTP handler, including its blocking database work. The mail, scheduled-action and call workers hold the same permit while they commit their outcomes.

A copy takes the exclusive permit, waits for operator commands and drains queued Usage writes. Its cut time is the time after this drain. Directory and S3 targets receive the same staged files.

| Writer or storage mode | What protects the cut |
| --- | --- |
| Running server | Requests and workers resume after the copy opens its readers and stages files that can change in place. A project deletion, import, internal database restore or publish that replaces a database waits for the SQLite readers to close. |
| Operator command | App operator commands take a shared file lock on the data directory. An external import also takes a shared lock on `apps/`. Owner suspension, resumption and startup repair take the root lock exclusively. A copy takes both locks exclusively to fix its readers. It releases the root at admission and releases `apps/` when the SQLite pages have been copied. |
| Restore, file-store migration or reconciliation | `hold_while_stopped` takes `kernel.lock` and an exclusive lock on the data directory before inspection. Keep the directory and lock file in place throughout the command. For an editor, build, reset or direct database repair on the live tree, stop the server and hold these same locks through the last write. A process or S3 client writing independently of this protocol can change the volume during capture. |
| SQLite | A read-only connection executes `BEGIN` and reads the schema. The backup API reads pages from that connection. A rollback-journal database is staged during the pause. A WAL reader can keep its view while new transactions commit. For a database protected by installation storage, the copy pins the view under the local read guard. After it copies the SQLite pages and releases the locks, it verifies the lease with the durable writer that supplied the view. A failed verification stops publication on every target. |
| Sources, artifacts, history, file indexes and blobs | The copy stages ordinary files during the pause. It opens local blobs by inode. It stages S3 blob bytes and durable internal backups before pausing writers, then checks that the file indexes, blob references and backup references still match the prepared set. It checks the length and recorded digest before publishing the manifest. |

### Budgets

- The pause has one 1,850 ms budget for draining and staging together. Health records a failed attempt if the budget expires.
- `KONAE_COPY_READERS` caps simultaneous pins (default 512).
- `KONAE_COPY_STAGE_BYTES` can lower the space budget below available disk space.
- Once writers resume, the copy has 60 seconds to materialize its readers.

After admission, the copy compacts the SQLite images, builds the manifest and sends it and the files to each configured target.

### Interrupted operations

An interrupted owner suspension leaves an intent in `konae.sqlite`. Konae finishes credential and ledger revocation at startup, before it serves. Keep the same copy destinations configured for that restart.

Some operations can leave an uncertain outcome: a release, an import, a project change, an action with declared effects, or a delivery. For each, the copy diagnostic names the subject, the phase and its record in `.copy-operations/`. Keep the record while you investigate the app, catalogue or delivery. If the commits cannot be verified, restore the last verified installation point into an empty volume.

An ordinary page read holds only the in-memory permit.

## Read-only observations

The 18 November 2026 sample used v0.10.0 at `af1a897` as its code reference. The observations below report counts. The tests create their own files with fictitious names.

| Installation | Observed | Policy comparison |
| --- | --- | --- |
| Production Konae | Six app folders each had four app SQLite stores. The data root had six SQLite files. Five appeared in the directory copy. Its manifest listed 637 entries, 255 blobs and 291,988,147 logical bytes. The service reported an encrypted S3 target every 3,600 seconds. | The five root snapshots match the Konae copy registry. The sixth database, `google.sqlite`, holds incomplete OAuth flows. The live data and directory target shared a filesystem. The sample alone cannot establish survival after volume loss. |
| Production internal history | Three records in that directory copy lacked their payload directories. The live directories held 12 files in total. | Each record needs a flat snapshot or a payload directory. A compound point can contain SQLite, a file archive and saved sources. The old writer omitted nested payloads. Issue #35 verifies the record's declared scope and byte count, including a data snapshot with no components. |
| Persistent local Konae, supplied sample | Four app folders had sources and secrets. Three had a published artifact, database, identity and Usage. None had a file index. | A draft may have only settings and sources, with optional secrets. Count it without creating `dist/`, an index or an empty database. Older drafts can also depend on `.konae/sources.json`. |
| Additional persistent root on mbpd | A metadata-only inspection counted five root SQLite files and two app folders with sources and secrets. One had an artifact, database, identity and Usage. Neither had a file index. | A separate non-Konae directory at the root lacked a policy. The inventory command refused certification. Its operator can identify the writer and decide how to recover that directory. |

The two supplied samples contain no counts for local mail keys or old source metadata. Disposable tests cover both. The production figures come from the supplied root and manifest survey. They establish neither a fresh production scan nor a successful restore from that point.

## For people who change Konae

The [version 2 policy matrix](../../kernel-rs/kernel/src/inventory.tsv) is the source of `--policy`.

### Write paths

Paths below the crate names are relative to `kernel-rs/<crate>/src/`. The same runtime writes for browser, HTTP and local operator calls. Some apparent reads also write. For example, an export opens download transfers, and app page visits can enqueue Usage.

| Entry point or process | Code and stores it changes |
| --- | --- |
| Owner MCP and editor | `konae/mcp/` handles project tools and audit. `konae/projects/` saves source revisions and manages release plans in `konae.sqlite`. Project deletion removes addresses and access, records the project in `installation_deleted_projects` and keeps its rows and uploaded bytes. Without installation storage the folder moves to `deleted/`. `konae/owners/` writes owner identity, sessions, admission codes, and delegated credentials. |
| Source edit, publish and start from a folder | `kernel/app_folders/` reads and writes sources and opens app folders. `kernel/deployments/` stages the artifact and database, activates the release, and records applied settings. `kernel/modules/` writes changes to module state. |
| Server Actions and Functions | `kernel/actions/` executes statements. `kernel/integrations/http.rs` manages API keys and records replay claims. `kernel/functions/invocation.rs` records idempotency receipts alongside the rows it changes. |
| App account administration | `kernel/app_accounts/` writes identity, expirations, and sign-in challenges. Account and API key administrators also write the revocation ledger. |
| Upload, replace and delete | `kernel/files/` updates the index and uses `kernel/file_store.rs` to store local or S3 bytes. `kernel/server/transfers.rs` holds upload receipts and temporary transfers. |
| Data import, export and inner restore | `kernel/app_folders/package.rs` snapshots and checks export parts. `kernel/app_folders/import.rs` backs up the selected parts before replacing live files, identity, Usage, or sources. The Owner's MCP records the result. |
| Jobs and mail | `kernel/schedule.rs` runs mutations. `kernel/usage.rs` records run outcomes and Signals. `kernel/installation/mail.rs` writes the queue and mailboxes. `kernel/integrations/calls.rs` leases outbox entries and runs continuations. |
| Addresses and maintenance | `kernel/routing/` writes address records. `kernel/installation/` writes maintenance markers and the installation hold, and reconciles identities. |
| Offline or outside the server process | `kernel/server/operator.rs` runs SQL, changes accounts, keys, modules, and maintenance, and imports into a stopped Kernel. `kernel/file_store.rs` migrates the blob store and reconciles orphan bytes. `kernel/copies/` snapshots, prunes, and restores. A folder author's build, local reset, or filesystem edit can replace files outside the server's locks. |

### Reproduce the checks

Run from the repository root. The storage tests use temporary directories. The aggregate fixtures recreate the observed store shapes and blob count. They do not reproduce private contents or the logical byte total.

```sh
export RUSTUP_TOOLCHAIN=1.91.0 CARGO_BUILD_JOBS=2 CARGO_PROFILE_DEV_DEBUG=0
cargo test --locked --offline --manifest-path kernel-rs/Cargo.toml --workspace --test inventory
cargo test --locked --offline --manifest-path kernel-rs/Cargo.toml -p kernel a_declared_store_or_module
bun install --cwd examples/site --offline --frozen-lockfile
bun test --timeout 120000 scripts/inventory-policy.test.ts scripts/docs-site.test.ts
cargo test --locked --offline --manifest-path kernel-rs/Cargo.toml --workspace
```

| Matrix test group | Evidence checked by the suites |
| --- | --- |
| `samples` | The Konae command counts the two fixture layouts. The tests compare every entry's size and modification time before and after. An orphaned record, missing settings, unknown store, wrong file type or symbolic link fails. A restored empty-data marker has its own count. |
| `profiles` | Each binary runs its own inventory command before startup. The registry test removes root, app and module policies and adds an undeclared-in-policy store. The Bun test checks declared filenames and layout paths even if a fixture has never created them. |
| `legacy` | `a_copy_restores_a_legacy_draft_without_creating_optional_stores` reads the same editor document before and after directory restore, including the old name, timestamp and directories. |
| `contracts` | `a_restore_keeps_api_keys_live_and_an_import_revokes_them`, `the_incoming_identity_keeps_the_live_sessions_and_keys` and `restoring_a_backup_first_backs_up_the_live_database` exercise the three access contracts. |
| `files` and `addresses` | `a_copy_of_an_s3_installation_carries_the_file_bytes` checks that restored bytes live in the folder. `a_copy_carries_the_custom_domain_with_the_record_and_the_maintenance_state` checks each address marker individually. |
| `recovery`, `mail` and `calls` | `a_restore_applies_the_revocation_record_or_holds_without_it`, `a_copy_carries_the_mail_queue_and_a_restore_sends_none_of_its_pending_jobs` and `test_calls_are_captured_across_restart_and_replies_run_then_once` check ledger failure, mail invalidation and worker state. The production outcome of an in-flight external call remains part of the #41 drill. |

### Verification on mbpd

These results describe the v0.10.0 inventory before internal database consolidation.

Both v0.10.0 binaries list 61 rows each with `inventory --policy` in catalogue version 2. On first startup in test mode, each disposable volume acquired `apps/`, `kernel.lock` and the test mail queue. The standalone volume also acquired `mail-key`. The Konae volume acquired `owners.sqlite`. Both answered the health request and passed inventory after shutdown.

The #45 fixture starts the standalone Kernel, opens three Deployments and a draft in Konae, then imports data with the offline Kernel. The custody regression inventories this volume and restores its directory copy. On the restored volume, the first inventory leaves the key absent. An offline import creates it with mode `0600`. The next inventory counts one key, three Deployments and four app folders. Adding an unregistered root file makes the command exit with status 1.

```sh
cargo build --locked --offline --manifest-path kernel-rs/Cargo.toml --bin kernel --bin konae
python3 ops/tests/inventory-mail-key.py
```

| Issue #36 criterion | Observed result |
| --- | --- |
| Versioned matrix and write paths | Both binaries resolved all seven declared modules, all four app database names and their respective installation databases. The standalone binary refused an owner store. |
| Real installation comparison and optional data | The production survey accounted for the sixth root database and exposed three missing backup payloads. The additional local root refused certification. The fixtures retained their original entries and timestamps. A directory restore reopened the original legacy draft with zero Deployments and no app data directory. Listing keys, secrets and calls on a static app left the optional stores absent. Importing an ownerless file left the app identity database absent. |
| Refuse a missing policy and distinguish the operations | Removing any one of a registered root store, an app database or the page module policy failed validation. Registering a new account store without a snapshot also failed. The commands returned separate recovery instructions for an installation copy, portable app and internal backup. |

A separate trial on native MinIO on loopback recovered an S3-backed attachment from a directory copy onto an empty volume. The local file contained the original bytes. The smoke wrapper creates an empty bucket and supplies its endpoint and credentials to the file-byte test. The test only needs access to that bucket.

```sh
python3 tests/smoke/with-rustfs.py \
  cargo test --locked --offline --manifest-path kernel-rs/Cargo.toml -p kernel --lib a_copy_of_an_s3_installation_carries_the_file_bytes
```

The Rust workspace passed 635 tests and skipped the opt-in SQLite benchmark. Both binary inventory suites and the missing-policy regression passed again after the account-store and orphan-journal checks landed. The documentation and filename-policy suites passed 12 tests.

The three incomplete historical points still need the nested-restore check in #35. The additional mbpd root needs an operator policy for its unclassified directory.

## Read next

- [Operate an installation](../operate.md#data-directory-and-copies)
- [Export and import](./export-and-import.md)
- [Installation copy format v3](./block-copies.md)
- [Rehearse loss of the installation volume](../recovery-drill.md)

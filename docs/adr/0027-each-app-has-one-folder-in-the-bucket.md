# Each app has one folder in the bucket

Status: accepted.

Until 0.30 an app was spread over the bucket. Its rows were in `sqlite-wal/v1/<app>/`, its accounts, usage and secrets in three folders named after a hash, its sources in the folder of the installation, and its uploads at the root of the bucket. Nobody could say what an app stored, or remove what it no longer used, without reading the installation database first.

## Decision

One installation uses one bucket and one credential. Each app has one folder in it, and the installation has another.

| Folder | What it holds |
| --- | --- |
| `installation/` | The installation database and its configuration, the packages of imports and restores, and the backup made before each import |
| `apps/<app>/data/` | The app's rows, its draft and published sources, and its published build |
| `apps/<app>/identity/` | Accounts and sessions |
| `apps/<app>/usage/` | Usage |
| `apps/<app>/secrets/` | The app's secrets |
| `apps/<app>/files/` | Uploads |

Every folder that holds a database has a `head`, its `snapshots/` and its `segments/`. A segment's name starts with the last commit it holds, so a list of names says which ones a snapshot already contains.

Objects are compressed before they are encrypted. The first byte inside the envelope names the encoding, so an object that does not shrink is kept as it is. A snapshot is cut into blocks of 1 MiB, and a new snapshot uploads only the blocks that changed.

An upload is stored once, in `files/`. The app cut names a range of that object and the digest of its bytes, so recovery, copies and restore points read it there. Before, the cut kept a second copy of every upload. An upload with a name that the operator chose keeps that second copy, because its name can be used again.

So deleting an upload removes it from the app at once and leaves the object. The sweep of [ADR-0028](0028-a-restore-point-names-what-the-bucket-already-holds.md) removes it after the last restore point that names it.

## The volume records the layout

`.s3-storage-enrollment` in the data directory names the layout, 1 or 2. A new installation starts with layout 2. A volume that has no record, such as an empty disk after a loss, looks in the bucket for the installation's head in one layout and then in the other. A bucket that already holds an installation refuses a new one. `files-store.json` records the layout of the uploads too, so a Kernel refuses to look for them in the other one.

The encryption binds each object to its folder. So an object cannot be moved to the new layout, only read and written again. An operator does that with `storage-migrate`, which writes layout 2 next to layout 1 in the same bucket and stores the installation's head last. Until that head exists every volume opens layout 1. [Move an installation to one folder per app](../operate.md#move-an-installation-to-one-folder-per-app) has the steps. Konae 0.30 reads and writes both layouts, and the next version drops layout 1.

## Consequences

- An operator can list one folder to see what an app stores and how much it takes.
- A version before 0.30 refuses a volume that records layout 2. An installation on layout 1 can still go back to 0.29.1.
- A saved copy from an earlier version restores into either layout.

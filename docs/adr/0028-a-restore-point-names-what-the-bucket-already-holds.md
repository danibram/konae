# A restore point names what the bucket already holds

Status: accepted.

Until 0.30 an installation in S3 copied itself every hour into `copies/`, in the same bucket. Each round read the heads of every app, asked the bucket for every object they named, and wrote a manifest that grew with the installation. An app that nobody opened still cost requests 24 times a day. The history that no copy and no head named stayed in the bucket forever, because nothing could tell which objects were in use.

A point in the same bucket protects against a mistake, such as a bad migration or a deleted row. Losing the bucket also loses its points.

## Decision

With one folder per app ([ADR-0027](0027-each-app-has-one-folder-in-the-bucket.md)), a scheduled round writes restore points instead of copies.

- A point of an app is one object, `apps/<app>/data/points/<time>`. It records the source references. For a published app it also holds the four confirmed database heads. The head for the rows names the published build. A project that has never been published has no database heads.
- A point of the installation is one object, `installation/points/<time>`. It holds the head of the installation database, the references that its rows name, and the apps that the round could not save.
- A round checks resident apps, apps opened since the previous round and projects with new or changed source or publication references. It writes an app point only when its contents differ from the last one.
- The state at a time is the newest point at or before it. A round that found nothing new writes none.

```mermaid
flowchart LR
  P["09:00<br/>File added"] --> F[("One file<br/>in S3")]
  Q["10:00<br/>Row edited"] --> F
  R["11:00<br/>File deleted"] -.-> C["No file reference"]
```

Suppose someone uploads a file before 09:00, edits a row at 10:00 and deletes the file before 11:00. The first two points share one file. The app stops serving it on deletion, but a restore to either earlier point still needs its bytes. The sweep can remove them once the current state and every retained point have dropped the reference.

A point stays for 48 hours after the next one replaces it. The last point of a UTC day stays for 30 days after its replacement. The newest point stays until another replaces it or the project is deleted. An app point stays one more day, so a listed installation point always finds the app points it needs.

### A restore keeps the state it replaces

A restore reads the chosen point first. Then it writes a point with the current state, and only then replaces the data. If that point cannot be written, it stops. An operator whose current data is already damaged can go on with `--discard-current`. Uploads return to the bucket from the app cut, also the ones that somebody deleted after the point. The restored catalog names the build of each app, so an empty disk serves them.

### The sweep

When an app changes, the Kernel stores the [captured WAL tail](0018-s3-holds-the-confirmed-sqlite-history.md#keep-the-active-wal-tail-in-the-head) under its reserved key before publishing the point. The saved head names that immutable segment. Verification only reads the bucket.

The sweep protects a live tail's prefix and follows its predecessor. It also checks the segments that every retained point names. Before deleting, it checks the exact keys along each chain. A saved segment can end inside a longer live segment, so an object count alone cannot show whether every link is present.

A sweep removes the objects of one folder that neither the current heads nor a kept point can reach. In an app's folder that includes the uploads that no app cut names.

1. It reads the heads and the points, and collects every object they name.
2. It lists the folder. If an object they name is missing, it stops and removes nothing.
3. It writes down the objects that nothing names and that are older than `KONAE_STORAGE_SWEEP_SECONDS`.
4. The next visit, at least that long after, removes the ones that nothing names yet.

A write never names an object that the current head does not name, so an object that both visits found unused cannot come back. Two kinds of object are the exception. The name of a saved source is the hash of its content, so writing one and removing one exclude each other. An upload keeps its ID, so an import, a restore or a retry can bring back one that is still stored. The store records that upload before it reuses it, and a sweep that read the heads earlier keeps it. Before each batch of removals the Kernel checks that it still holds the installation's lease.

By default, the sweep waits a day before its first visit. On a quiet app it schedules further visits at least five days apart while objects or points await removal. [Changing the delay](../operate.md#restore-points-in-the-bucket) changes that schedule. A zero delay disables the sweep.

[Deleting a project](../reference/projects-and-releases.md#delete-a-project) retains its final data. For retention purposes the start of the next UTC day replaces its last app point. The folder of a published app that a restore turned back into a draft is not swept while its points hold databases. An unfinished publication, import or restore keeps the sweep away from that app.

## Consequences

- The cost of protecting an app follows its use. The Kernel skips sleeping apps with unchanged references when recording points. A separate directory copy still reads their heads.
- A point is small and copies nothing, and undoing a mistake reads only what the app needs.
- Points do not protect from losing the bucket or its credentials. `konae restore --export` writes a point as a complete directory copy, and `KONAE_COPY_DIR` still sends complete copies to another disk.
- An installation on layout 1 keeps its copies in `copies/` as before.
- Copies made by earlier versions restore with `--from`, and apply what was revoked since.

## Alternatives

- **Object versions of the provider.** Each provider bills and expires them in its own way, MinIO needs them turned on, and they say nothing about which versions belong together.
- **A lifecycle rule by age.** A block of an old snapshot can still be part of the newest one, so its age says nothing about its use.

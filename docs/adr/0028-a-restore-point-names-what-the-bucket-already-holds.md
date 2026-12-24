# A restore point names what the bucket already holds

Status: accepted.

Until 0.30 an installation in S3 copied itself every hour into `copies/`, in the same bucket. Each round read the heads of every app, asked the bucket for every object they named, and wrote a manifest that grew with the installation. An app that nobody opened still cost requests 24 times a day. The history that no copy and no head named stayed in the bucket forever, because nothing could tell which objects were in use.

The bucket already holds the history of every database as immutable objects. A copy inside the same bucket protects from a mistake, such as a bad migration or a deleted row. It never protected from losing the bucket.

## Decision

With one folder per app ([ADR-0027](0027-each-app-has-one-folder-in-the-bucket.md)), a scheduled round writes restore points instead of copies.

- A point of an app is one object, `apps/<app>/data/points/<time>`. It holds the four confirmed heads of the app at one moment, and the references of its sources. The head of its rows names the published build.
- A point of the installation is one object, `installation/points/<time>`. It holds the head of the installation database, the references that its rows name, and the apps that the round could not save.
- A round writes a point only for an app that was open since the last one, or whose publication changed. An app that nobody opens causes no request.
- The state at a time is the newest point at or before it. A round that found nothing new writes none.

A point stays for 48 hours after the next one replaces it. The last one of each day stays for 30 days, and the newest one stays always. An app point stays one more day, so a listed installation point always finds the app points it needs.

### A restore keeps the state it replaces

A restore reads the chosen point first. Then it writes a point with the current state, and only then replaces the data. If that point cannot be written, it stops. An operator whose current data is already damaged can go on with `--discard-current`. Uploads return to the bucket from the app cut, also the ones that somebody deleted after the point. The restored catalog names the build of each app, so an empty disk serves them.

### The sweep

A sweep removes the objects of one folder that neither the current heads nor a kept point can reach. In an app's folder that includes the uploads that no app cut names.

1. It reads the heads and the points, and collects every object they name.
2. It lists the folder. If an object they name is missing, it stops and removes nothing.
3. It writes down the objects that nothing names and that are older than `KONAE_STORAGE_SWEEP_SECONDS`.
4. The next visit, at least that long after, removes the ones that nothing names yet.

A write never names an object that the current head does not name, so an object that both visits found unused cannot come back. Two kinds of object are the exception. The name of a saved source is the hash of its content, and an import or a restore can bring back a deleted upload under its ID. Writing one of them and removing one exclude each other. Before each batch of removals the Kernel checks that it still holds the installation's lease.

A sweep visits a folder one day after its last change. If nobody changes the app again, it returns every five days until it has nothing left to remove, at most eight times for an app with a month of points. So a point of a sleeping app, and what only that point needs, can stay up to ten days longer than the rule says. The folder of a deleted project keeps its last state for good, because deletion keeps the data. Its points expire like those of any other app, and what only they need goes with them. The folder of a published app that a restore turned back into a draft is not swept while its points hold databases. An unfinished publication, import or restore keeps the sweep away from that app.

## Consequences

- The cost of protecting an app follows its use. A round over a thousand sleeping apps makes no request for them.
- A point is small and copies nothing, and undoing a mistake reads only what the app needs.
- Points do not protect from losing the bucket or its credentials. `konae restore --export` writes a point as a complete directory copy, and `KONAE_COPY_DIR` still sends complete copies to another disk.
- An installation on layout 1 keeps its copies in `copies/` as before.
- Copies made by earlier versions restore with `--from`, and apply what was revoked since.

## Alternatives

- **Object versions of the provider.** Each provider bills and expires them in its own way, MinIO needs them turned on, and they say nothing about which versions belong together.
- **A lifecycle rule by age.** A block of an old snapshot can still be part of the newest one, so its age says nothing about its use.

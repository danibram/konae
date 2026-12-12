# Konae separates its control plane from sharded Kernel nodes

Status: proposed. Extends [ADR-0001](0001-an-app-is-one-folder-that-the-kernel-serves-with-or-without-konae.md) and [ADR-0020](0020-apps-open-on-demand-with-per-database-heads.md).

[ADR-0020](0020-apps-open-on-demand-with-per-database-heads.md) and [ADR-0021](0021-historical-copies-run-per-app-in-object-storage.md) address idle cost, startup and recovery on one machine. Measure the remaining limits before adding nodes. Once *active* traffic, Functions workers, SQL concurrency, or scheduled workloads exceed what a single host can serve, one `konae` process holding `hold_kernel_lock` becomes the final bottleneck:

- All apps share one process's global SQL admission pool (`STATEMENTS_PER_INSTALLATION = 64`), Functions worker pool (`KONAE_FUNCTIONS_INSTANCES = 8`), CPU, and RAM.
- All owner operations, editor conversations, project metadata, and installation mail queue writes contend on one shared `konae.sqlite` writer.

## Decision

### Single-node stays the default; multi-node reuses the same app contract

- Running a single `konae` binary (or standalone `kernel`) remains the default for local development and small-to-medium installations.
- Multi-node scaling introduces no change to the app folder layout, Validation Gate, Server Actions, Functions, or export/import format. An app exported from a sharded installation still runs unchanged on a single `kernel` binary.

### Control plane vs. sharded Kernel data plane

- **Control plane (`Konae`):** owns owner accounts, OAuth, the owner's MCP on `/mcp`, Projects, draft/published source references, managed builds ([ADR-0019](0019-konae-builds-the-reviewed-capsule.md)), editor conversations, and the Deployment placement directory (which Kernel node currently serves each app).
- **Data plane (sharded `Kernel` nodes):** each Kernel node runs on ephemeral local disk against the shared `KONAE_STORAGE_*` bucket and serves the subset of Deployments assigned to it. Each node maintains its own bounded LRU cache of resident apps ([ADR-0020](0020-apps-open-on-demand-with-per-database-heads.md)) and its own local SQL and Functions worker budgets.
- **Routing edge:** an edge proxy routes each request by `Host` (generated hostname or custom domain) or `/p/<name>` path address to the Deployment's assigned Kernel node, caching placement lookups and refreshing on node-redirect (`421` / placement miss).

### Recoverable ownership handoff

Start this phase only when measurements identify a saturated resource on
one node. The installation catalog records placement and the generation of
a pending move. A route refresh follows placement changes.

For a planned move, stop admission and timers at the source, drain work
and flush telemetry, then release the database heads. The destination
changes ownership of all four heads under the reserved generation before
admitting requests or running jobs. When a source disappears, the
destination honors foreign lease deadlines. After a partial handoff,
resume the pending generation and keep the app closed until the four
heads agree with placement. A previous generation can try to publish only
with the last ETag it was authorized to use.

### Isolating high-churn control-plane stores

- App-scoped durable queues (Calls, Notify intents, File intake, Documents) stay inside each app's own `database.sqlite`, keeping them naturally sharded with the app.
- Installation-wide stores that remain on the control plane are split by write profile when scaling out: low-churn catalog and placement metadata (`projects`, `owners`, `credentials`, `placement`) are isolated from high-churn operational queues (`mail` delivery bookkeeping and editor `conversations`) so email retries or active editor chats do not contend with publishing or routing lookups.
- In multi-node mode, the control plane exposes a clear storage seam so installations that outgrow a single S3-backed `konae.sqlite` can move control-plane metadata to a dedicated transactional store (e.g., Postgres) without altering any app's SQLite or app folder contract.

## Rejected options

- **Active-active multi-writer SQLite per app.** Breaks SQLite's single-writer model and adds distributed locking or conflict resolution to every Server Action, for a workload where per-app write throughput fits comfortably on one writer while scale comes from hosting many apps.
- **Moving app rows out of SQLite into a shared multi-tenant database.** Violates Konae's core rule that an app is one portable folder with its own database, accounts, and SQL rules ([ADR-0001](0001-an-app-is-one-folder-that-the-kernel-serves-with-or-without-konae.md), [ADR-0008](0008-an-app-leaves-by-export-and-returns-by-import.md)).
- **Running all cron/schedule loops on every Kernel node with distributed locks per tick.** Adds unnecessary coordination; assigning each app to one owning shard makes scheduled execution local and deterministic.

## Consequences

- Active SQL concurrency, Functions worker pools, CPU, memory, and local LRU cache capacity scale horizontally with the number of Kernel nodes.
- Owner MCP tools that touch live app state (`release_apply`, `database_execute`, `app_users`, `project_export`, `project_import`) proxy through the control plane to the app's owning Kernel node (or execute on the node assigned to maintenance).
- Operations that span all apps (`usage_overview`, custom domain uniqueness, path-address uniqueness) read from the control-plane catalog rather than scanning local folders on one disk.
- Single-node deployments incur zero additional moving parts; multi-node routing and placement activate only when configured.

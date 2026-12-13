# Assign each Deployment to one Kernel node

Status: proposed.

A single `konae` process shares SQL admission, Function workers, CPU and memory across apps. Owners, mail and editor conversations also share one installation writer. [Opening apps on demand](0018-s3-holds-the-confirmed-sqlite-history.md#open-apps-on-demand) reduces idle costs. Before adding nodes, [measure the second app's read latency during writes and file transfers](../operate.md#measure-two-apps-on-the-same-writer). A catalog lookup benchmark cannot show that cost. The [scaling plan](../plans/escalar-apps-durables.md) stops at one node if it meets the targets.

## Proposal

Keep the single binary as the default. In a multi-node installation, Konae would own accounts for owners, OAuth, owner MCP, Projects, conversations, builds and the placement catalog. Each Kernel node would serve its assigned apps using local SQL and worker budgets, a bounded cache and the shared installation bucket.

The router would resolve hostnames, custom domains and path addresses through placement. A miss or HTTP 421 would refresh the cached assignment. Owner operations on live state would follow the same assignment. Installation-wide lookups and address uniqueness checks would use the catalog.

### Transfer ownership as one generation

1. Reserve the move and record its generation in the catalog.
2. Stop admission and timers at the source, drain work, flush telemetry and release owned heads. If the source disappears, wait for foreign leases to expire.
3. At the destination, acquire all four database heads under the reserved generation. Resume an interrupted move under that same generation. Keep the app closed until every head agrees with placement.
4. Refresh routing and admit requests and jobs. An old writer's last authorized ETag cannot replace a head that has changed.

## Trade-offs

One owning node keeps timers local and avoids coordinating every tick or resolving concurrent SQLite writers. App queues stay with the app. Moving rows to a shared database would break [folder portability](0001-an-app-is-one-folder-that-the-kernel-serves-with-or-without-konae.md).

Adding nodes would increase total capacity while each app still has one writer. If measurements show contention on the installation writer, separate delivery bookkeeping and conversations from catalog changes. A different transactional store for installation metadata would leave app SQLite files, checks and exports unchanged.

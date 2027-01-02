# The installation grants background work for one app account

Status: accepted.

A user can sign out while a long document is still being processed. A [retained Files consumer](../file-intake.md#publish-markdown-without-a-session) can compute Markdown from one delivery without a user session. Some apps also need to select the next job from private rows and resume it one page at a time. Those operations need an actor.

## Decision

The operator may name a Deployment, an active app account and an authenticated POST Function in the [installation's background configuration](../operate.md#let-a-trusted-app-process-work-after-sign-out). The Kernel supplies that account as the actor for this invocation. It checks the account and current release again before each phase. An HTTP caller still needs a session. Neither the query string nor a job ID proves that the worker made the request.

The app supplies two authenticated queries. Both bind the actor ID and return at most one row. The app's SQL must use that binding to restrict the rows.

| Query | Meaning of one row |
| --- | --- |
| `ready` | Send this row to the Function to claim the next job. |
| `pending` | Block publication while this account has outstanding work, including work between steps. |

The Kernel provides a fresh key for each step. The `claim`, `run` and `fail` phases share that key and have separate idempotency keys. A new step can follow a crash. The app must check the lease, cursor and revision in its mutations so an expired attempt cannot overwrite later work. A failure callback can itself fail, so leases must expire without it.

## Consequences

- The grant applies to future releases. Publication checks the proposed selectors and Function. Before adding both selectors for the first time, inspect existing work. The old release has no pending query to run.
- A configured worker checks the app even when nobody visits. It can reopen a sleeping app. Installations without grants start no such worker. Kernel test mode skips it.
- The [app folder](0001-an-app-is-one-folder-that-the-kernel-serves-with-or-without-konae.md) carries the queries, Function and job rows. A move requires the destination operator to review the code and grant authority separately. Removing the grant and restarting ends this access.

## Alternatives

Keeping a browser session alive would tie processing to a device and its credentials. A scheduled Function has no app user ID. Giving it an arbitrary actor from the app's own declaration would let a release choose whose account to use.

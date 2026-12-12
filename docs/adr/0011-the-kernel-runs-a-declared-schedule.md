# The Kernel schedules mutations and cron jobs

Status: accepted.

A hold must expire even when nobody visits the app. A browser timer stops when the page closes. Repeating an expiry condition in every query also leaves stale rows in place. The Kernel runs declared work with one shared timer.

## Decision

| Rule | SQL mutation with `schedule` | Function in `crons.json` |
| --- | --- | --- |
| Declaration | A no-input mutation with `every` from 5 minutes to 24 hours, or `daily` at a UTC time. | A cron expression and a Function with `scheduled` access. |
| First run | Treat the first observed slot as done. Intervals count from the Unix epoch. Daily slots start at the declared UTC time. | Start checking at the next minute boundary. |
| Recovery | Record the slot with the business change. Retry a failed run at the next check. Catch up once after missed slots. | Claim the slot before invocation. Attempt at most once per matching minute. Skip missed minutes and wait for the next match after failure. |
| Caller | Bind `kernel.now` at execution and `actor` to null. The normal runtime endpoint refuses a scheduled mutation. A separately declared HTTP route keeps its caller checks. | Pass an empty POST with `cron` and `scheduledAt`. The actor has no user ID. |

The timer checks at minute boundaries and skips apps in maintenance. Within an app, scheduled mutations run in name order and cron jobs in ID order. A busy batch prevents overlap of the same kind. The [installation catalog](0018-s3-holds-the-confirmed-sqlite-history.md#open-apps-on-demand) can wake a dormant app for due work.

### Mutation receipts

Each mutation holds the data lock and uses the normal SQL deadline. A zero-row run succeeds even with a guard. A changed row can produce a Signal and a [notice intent](0012-email-leaves-through-one-queue-to-addresses-the-app-has-proved.md).

The business transaction records its slot in `__konae_schedule_slots`. The Kernel reconciles the cursor in `usage.sqlite` from that receipt. Recording only the cursor after the mutation would let a crash repeat a committed change. Usage retains run time, outcome, changes and errors.

## Consequences

Export carries the slot state. Historical restore keeps run history and resets the timer to the current slot. The editor preview has no timer. `konae dev` pauses automatic runs. Manual tests leave automatic slots unchanged. See [scheduled mutations](../reference/usage-and-signals.md#scheduled-work) and [Function cron jobs](../functions.md#run-a-function-on-a-cron-schedule).

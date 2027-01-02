# The installation delivers account mail and mutation notices

Status: accepted.

A provider outage must not hold open a request. A public form must not let a visitor choose arbitrary recipients. The installation manages delivery while the app declares which change warrants a notice.

## Decision

### One queue and two ways to enqueue

The worker drains a persistent queue in `konae.sqlite`. Jobs belong to the installation and stay out of app exports. Maintenance holds an app's mail.

[Account challenges](0003-an-account-proves-its-email-before-it-holds-a-session.md) use fixed verification, invitation and recovery templates. Issuing the challenge also writes its job. SQLite in WAL mode can commit attached files separately, so a crash can leave an app challenge without mail or a job without a challenge. The worker checks that the challenge is still open before sending. A person missing a link can request another.

A mutation that changes rows commits its `notify` intent with the business change. The worker hands the intent to the installation queue and records the outcome. A delivery failure cannot undo the mutation. Usage reports notice failures separately.

### Waking the worker

The queue owns the transaction for notices, receipt deduplication and provider events. It wakes the worker after attempting the commit, even if SQLite reports an error after storing it. The identity store still owns the challenge transaction. The queue wakes the worker when that operation returns, including on error. The worker reads durable state to decide what to send.

With no work or deadline, the production worker waits for a notification. A retry, an expiring lease, an outstanding receipt or a sender check can set the next deadline. In local test mode a separate process can enqueue mail, so the worker also checks at the [configured interval](../operate.md#environment-variables).

A due job or receipt can reopen a [sleeping app](0018-s3-holds-the-confirmed-sqlite-history.md#open-apps-on-demand). The worker holds one app handle at a time and limits claims, expired SMTP leases and receipt updates to that app. If a copy blocks admission, the worker leaves that app's work pending and continues to the next app.

### Recipients and content

| Target | Recipient |
| --- | --- |
| `owner` | The app's contact email in `konae.json`. Konae fills it on first publish when it knows the owner's address. |
| `actor` | The active, verified account calling the mutation. |
| `column` | Up to 50 active, verified accounts identified by IDs in changed rows, in account ID order. Each sees only the rows that name it. |

The Kernel appends its own `RETURNING` to capture only the declared columns inside the mutation. A second query could miss deleted rows or see later edits. The caller never receives these rows. Inputs and row values cannot supply email addresses. Templates escape HTML, strip control characters from values and keep the subject on one line. See [notice declarations](../reference/usage-and-signals.md#guards-schedules-and-notices).

Account mail and notices have separate budgets under a shared installation limit. Recipient and client limits count account requests even when no job follows, so the response cannot reveal whether an account exists. See [Email limits](../limits.md#email).

### Delivery and failure

Jobs track pending, provider acceptance, delivery and failure separately. The job ID identifies retries and authenticates the AES-256-GCM seal on links. The Kernel discards sealed text on acceptance or failure. Rotating the sealing key can invalidate pending links.

[`KONAE_MAIL_TRANSPORT`](../operate.md#account-email) selects Resend, SMTP or a development mailbox. Sender checks run at startup, on demand and periodically after refusal. When the sender is unavailable, signup and recovery return 503. Notices fail with `sender-not-ready`. A notice still waiting after a day expires.

The worker leases due jobs and backs off between attempts. Resend events require a valid Svix signature and timestamp. The Kernel deduplicates events and advances state only. SMTP has no idempotency key. A restart can repeat an account email after an unrecorded acceptance. An uncertain notice needs review before another send.

## Consequences

One queue avoids scanning every app's identity store and keeps pending messages out of exports. It also makes delivery bookkeeping share the installation writer. [Restore](0021-historical-copies-run-per-app-in-object-storage.md) retires pending jobs. The editor preview sends nothing. `konae dev` records mail in its test mailbox for `konae events`.

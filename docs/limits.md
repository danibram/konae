# Limits

This page lists the numbers a Capsule and a Deployment run into, for app authors and operators.

The Validation Gate and the Kernel both enforce the declaration limits. The Kernel alone enforces the runtime ones.

[The reference](./reference/README.md) states each rule with its refusal. The operator can change the file, email and call limits, and [Operate an installation](./operate.md#environment-variables) lists the variables.

## Declarations

| Limit | Value |
| --- | --- |
| Actions per project | 100 |
| Action name | Lowercase dotted words, at most 100 characters |
| Statement | One statement, at most 20,000 bytes |
| Bindings per action | At most 100 |
| String input `maxLength` | 1 to 100,000 |
| Guard message | 1 to 200 characters on one line |
| Schedule `every` | `5m` to `24h` |
| Schedule `daily` | A UTC time, `00:00` to `23:59` |
| Signal properties | At most 8 |
| Notice subject and body | 1 to 120 characters, and 1 to 2000 characters |
| HTTP route path | At most 200 characters |
| Webhook `fields` | 1 to 32 keys, each a JSON path of at most 16 steps and 200 characters |
| Call `body` | At most 32 keys |
| Call URL | At most 2048 characters |
| `connects` | At most 10 origins |
| Allowlist entries | At most 100 |

## Queries and databases

| Limit | Value |
| --- | --- |
| Rows | A top-level `LIMIT`, or one row, and a 1000-row cap |
| Response size | 2 MiB, counted as each column is read, a blob as its hex. The Kernel stops reading the row at the column that passes it. The limit also covers table browsing and notice rows. An oversized notice result rolls back its mutation |
| Statement time | 2 seconds, checked between SQLite steps |
| `LIKE` or `GLOB` pattern | 500 bytes |
| One value | 2 MiB |
| SQLite memory, all apps together | Half the detected memory capacity at startup. Uses 256 MiB when capacity is unknown. Override with `KONAE_SQLITE_HEAP_BYTES`. A statement past it fails with SQLite's out-of-memory error. See [SQLite memory](#sqlite-memory) |
| App database | 256 MiB |
| Accounts database, `identity.sqlite` | 64 MiB |
| Usage store, `usage.sqlite` | 128 MiB |
| Applying `schema.sql` | 30 seconds |

### SQLite memory

SQLite shares one ceiling across the process, including app databases, the installation's stores, owner sign-in and the mail queue. When SQLite reaches that ceiling, a statement can fail with an out-of-memory error and the process can keep serving. The automatic setting uses half the lowest value it detects among physical RAM and the Linux cgroup limits visible at startup. The process also uses memory outside SQLite.

## Requests and rates

| Limit | Value |
| --- | --- |
| Route request body | 64 KiB |
| Actions and routes without a session or key | 30 per 10 seconds per client address and Deployment |
| Actions and routes with a session or key | 120 per 10 seconds per app user or key |
| Action statements running at once | 4 per Deployment, queries and mutations together. A call that gets no slot within 2 seconds answers `rate-limited` with `Retry-After`, as a call over its address limit does. The count leaves out scheduled runs and the mutations a call's answer triggers |
| Unknown or revoked API keys | 10 per minute per client address and Deployment |
| Signature clock window | 300 seconds |
| Replay window for one signature | 600 seconds |
| Replay window for a provider's delivery | 72 hours |
| App or owner login and signup | 10 attempts per minute per client address, and 5 per minute for one email from one client address |
| Wrong passwords for one email | 100 per hour from all clients, at most 20 of them from one client address |
| OAuth client registrations | 10 per hour per client address |

An IPv6 client counts as its /64, and as its /48 for OAuth registration.

## Files

| Limit | Value |
| --- | --- |
| One file | 2 MiB, or `KONAE_FILE_MAX_BYTES`. `konae dev` applies the same 2 MiB |
| Deployment file quota | 20 MiB, the sum of the files it holds, or `KONAE_FILES_QUOTA_BYTES`. `konae dev` allows 1 TiB unless that names another |
| Files per Deployment | 10,000 by default. Set `KONAE_FILES_MAX_COUNT` from 1 to 20,000. The byte quota and 32 MiB export index limit still apply. |
| File name | First 180 characters kept |

## Email

| Limit | Value |
| --- | --- |
| Account email to one address | 3 a minute across the installation, and 10 a day for the owners or for each app |
| Account email asked for by one client address | 20 an hour |
| Account email per owner's apps, and per app | 100 a day each |
| Notices per app, per owner, and per recipient from one app | 200, 500 and 50 a day |
| Every email from the installation | 1,000 a day |
| Recipients of one notice run | 50 accounts, from at most 1,000 changed rows |
| A notice not sent | Fails after one day |

## Calls

| Limit | Value |
| --- | --- |
| Calls queued per app | 20 in any 60 seconds, or `KONAE_CALLS_PER_MINUTE` |
| One attempt | 10 seconds, and an answer of at most 64 KiB |
| Attempts | 5 |
| Finished calls kept in the outbox | 1000 per app |

## Accounts and credentials

| Limit | Value |
| --- | --- |
| Sessions per account | 20 |
| App session | Ends after [seven days without use](./accounts-and-access.md#how-long-people-stay-signed-in) |
| Owner session in the editor | Seven days after sign-in, or one hour on an installation using Clerk |
| Verification link | 24 hours |
| Invitation link | Seven days |
| Recovery link | 30 minutes |
| Passkey link | Seven days for a new account without email. Ten minutes to add a passkey or reset an account |
| Accounts created with only a passkey | Refused once the app's account database holds 32 MiB, [half its limit](./accounts-and-access.md#let-people-sign-up-with-only-a-passkey) |
| Entering as a user | One use within two minutes |
| Emails per `app_invitations_create` | 1 to 50 |
| API keys per Deployment | 50 live keys |
| `konae login` token | 24 hours, or one hour on an installation using Clerk |
| Owner sign-in page token | 1, 7 or 30 days. Clerk caps it at 1 hour. It grants `read`, or `read`, `write` and `publish` |
| `token_create` | Up to 30 days, or one hour under Clerk |
| OAuth token | 24 hours for a client that redirects to `127.0.0.1`, `localhost` or `[::1]`. One hour otherwise or under Clerk. No refresh token |
| Owner invitation code | 14 days by default, `1h` to `90d` |

## Sources, transfers and publishing

| Source limit | Value |
| --- | --- |
| Files in `app/` | At most 1000 |
| Decoded source bytes | 20 MiB total across all files |
| Source path | At most 240 bytes |
| Serialized sources upload | 32 MiB |
| Source transfer blocks | At most `chunkBytes`, 4 MiB on the owner MCP |
| Release JSON | 26 MB |

The source byte limit counts decoded bytes. JSON escaping can make the upload larger, so the 32 MiB serialized transfer cap is a separate check. Sources and release artifacts travel in separate uploads. The artifact has its own 1000-file and 16 MiB decoded limit.

| Limit | Value |
| --- | --- |
| Transfer block | At most `chunkBytes`, which `transfer_begin` answers: 4 MiB for an owner, 64 KiB for an app user or visitor, base64 |
| MCP request | 200,000 bytes, except an owner's `transfer_write` at 5,657,944 bytes |
| Owner transfers | Expire after one hour, eight at a time per owner, 128 per installation |
| App user transfers | Expire after 10 minutes, two at a time per app user, 32 per Deployment |
| Visitor transfers | Two at a time per client address, 16 per public Deployment |
| Owner transfer size | Up to 32 MiB by default. Export components and asset bundles have separate limits |
| Artifact | At most 1000 files and 16 MiB after base64 is decoded |
| [Static assets](./cli.md#publish-static-assets) | 50,000 files totaling 256 MiB per release, including files reused from the previous release |
| [Asset bundle](./mcp-tools.md#publish-static-assets) | 24 MiB for the JSON index including its final LF, plus the bytes of new or changed files |
| Asset paths | Up to 512 UTF-8 bytes relative to `assets/`, 32 path segments and 255 bytes per segment |
| Export components | Database 256 MiB, accounts 64 MiB, Usage 128 MiB, files within the destination's quota |

## Usage store

The store keeps 400 days and at most 100,000 rows of totals, the newest 50,000 Signals and the newest 10,000 scheduled runs. A string property keeps its first 128 bytes.

## Server functions

Server function request bodies have a separate 100,000,000-byte limit and an 8 MiB aggregate pending-chunk budget. These do not raise worker memory, action, query, response or file limits. See [Server functions](./functions.md#separate-limits).

The initialization of each Function has 30 seconds to finish when you publish it. The Kernel refuses a slower one with `function.wasm-build-limit`.

## Read next

- [The Gate and the Kernel](./gate-and-kernel.md)
- [Server Actions](./server-actions.md)
- [Named divergences](./divergences.md)

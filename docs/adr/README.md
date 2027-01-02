# Architecture decisions

Update the existing record when a decision changes. Git keeps the previous text. Give a new question the next unused number. Keep retired numbers reserved. Use the [domain map](../architecture.md#domain-map) to find the implementation and tests for a decision.

## App folder and access

| ADR | Question |
| --- | --- |
| [0001](0001-an-app-is-one-folder-that-the-kernel-serves-with-or-without-konae.md) | What belongs to an app and what travels with it? |
| [0002](0002-browsers-reach-data-through-named-server-actions-and-owners-through-konae.md) | Who can open the app, what can make it private or public, and who can call a Server Action or use owner MCP? |
| [0003](0003-an-account-proves-its-email-before-it-holds-a-session.md) | Who can create an account by default, how long does a session last, and how do invitations, email proof and Google sign-in work? |
| [0015](0015-an-app-turns-on-the-modules-it-uses.md) | Which modules can the app use and who can change them? |
| [0023](0023-passkeys-for-private-apps.md) | How do public and private apps use passkeys? [Implementation plan in Spanish](../plans/passkeys-para-apps-privadas.md) |
| [0026](0026-apps-may-draw-their-own-access-screens.md) | Which access screens may an app replace, and what does Konae keep? |
| [0024](0024-owner-passkeys-and-installation-access.md) | How can an owner sign in with a passkey and view installation totals? [Verification plan](../plans/owner-passkeys-and-installation-access.md) |

## Editing and publication

| ADR | Question |
| --- | --- |
| [0007](0007-the-build-agent-edits-a-scratch-copy-and-operates-through-the-owners-mcp.md) | What may the build agent edit or run on behalf of the owner? |
| [0004](0004-the-gate-and-the-kernel-refuse-with-the-same-code-and-words.md) | Which SQL checks and refusals do the Gate and Kernel share? |
| [0006](0006-dist-is-the-publishing-contract-and-the-editor-builds-in-the-browser.md) | What do local and managed builds produce, review and publish? |
| [0005](0005-schema-sql-is-the-only-model-and-a-release-is-all-or-nothing.md) | How does the Kernel apply schema and release changes together? |

## Runtime

| ADR | Question |
| --- | --- |
| [0009](0009-file-bytes-go-through-one-store-and-the-index-stays-with-the-app.md) | Who can read uploaded files and where do the bytes live? |
| [0010](0010-the-kernel-keeps-usage-and-signals.md) | How do guards, Usage and Signals describe an action outcome? |
| [0011](0011-the-kernel-runs-a-declared-schedule.md) | When do scheduled mutations and cron jobs run or retry? |
| [0012](0012-email-leaves-through-one-queue-to-addresses-the-app-has-proved.md) | Which addresses can receive mail and what survives a delivery failure? |
| [0013](0013-http-routes-take-named-callers-and-calls-leave-through-the-kernel.md) | How do routes verify callers and how do outbound calls reach another service? |
| [0014](0014-an-app-answers-on-its-hostname-a-custom-domain-or-a-path.md) | Which hosts and path addresses can serve a Deployment? |
| [0016](0016-public-pages-and-search-indexing.md) | How do page queries, canonical URLs and search indexing work? |
| [0017](0017-typescript-functions-and-wasm-runner.md) | Which contract must every Functions runner implement? |
| [0029](0029-background-work-for-an-app-account.md) | Who can authorize a Function to keep working for an app account after sign-out? |

## Transfer and recovery

For a move to a new owner or installation, use [app export and import](0001-an-app-is-one-folder-that-the-kernel-serves-with-or-without-konae.md#export-and-import). For the same installation, [choose a recovery path](../reference/store-inventory.md#which-operation-to-run). A point refers to history in the live bucket. An independent copy carries its own data.

| ADR | Question |
| --- | --- |
| [0018](0018-s3-holds-the-confirmed-sqlite-history.md) | How does S3 confirm SQLite writes and reopen idle apps? |
| [0027](0027-each-app-has-one-folder-in-the-bucket.md) | Where does each app keep its objects in the bucket? |
| [0028](0028-a-restore-point-names-what-the-bucket-already-holds.md) | How does an installation go back in time without copying itself? |
| [0021](0021-historical-copies-run-per-app-in-object-storage.md) | How do historical copies restore one app or an installation? |

## Proposals

[0025](0025-serve-from-disk-and-replicate-to-s3.md) covers the experimental mode that serves from disk and replicates to S3 in the background.

[0022](0022-control-plane-and-sharded-kernel-nodes.md) proposes moving a Deployment between Kernel nodes. The [scaling plan](../plans/escalar-apps-durables.md) lists the evidence each change needs.

## Earlier references

- ADR-0008 moved to [Export and import in 0001](0001-an-app-is-one-folder-that-the-kernel-serves-with-or-without-konae.md#export-and-import) and [restore scope in 0021](0021-historical-copies-run-per-app-in-object-storage.md#choose-the-restore-scope).
- ADR-0019 moved to [Managed builds in 0006](0006-dist-is-the-publishing-contract-and-the-editor-builds-in-the-browser.md#managed-builds).
- The on-demand storage decision in ADR-0020 moved to [Database ownership and on-demand opening in 0018](0018-s3-holds-the-confirmed-sqlite-history.md#claim-each-database-head-on-write).
- The older ADR-0020 reference in the Functions benchmark means [runner performance in 0017](0017-typescript-functions-and-wasm-runner.md#engine-independent-adapters-and-starlingmonkey-default).

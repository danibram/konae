# Architecture decisions

Each record states one standing decision as it holds now, with its reason and the options it rejected. When a decision changes, its record changes, and git history keeps the earlier text. A new decision that fits no record gets the next free number.

## Core & App Folder

| ADR | Decides |
| --- | --- |
| [0001](0001-an-app-is-one-folder-that-the-kernel-serves-with-or-without-konae.md) | One app folder everywhere; the Kernel is a library and a binary, Konae is built on it; owners live in Konae and users in the app |
| [0004](0004-the-gate-and-the-kernel-refuse-with-the-same-code-and-words.md) | The Validation Gate and the Kernel share every rule, the query bound and one table of refusal codes |
| [0007](0007-the-build-agent-edits-a-scratch-copy-and-operates-through-the-owners-mcp.md) | The build agent runs in the browser, edits a scratch copy behind the Gate, and uses the owner's MCP pinned to the open project |
| [0008](0008-an-app-leaves-by-export-and-returns-by-import.md) | Export and import of the app folder; maintenance; copies, restore and the revocation record |

## Data, Auth & Files

| ADR | Decides |
| --- | --- |
| [0002](0002-browsers-reach-data-through-named-server-actions-and-owners-through-konae.md) | Browsers reach data only through named Server Actions; the Kernel owns visibility and the Signup Policy; owners operate through Konae's MCP; hosted code stays on its own origin |
| [0003](0003-an-account-proves-its-email-before-it-holds-a-session.md) | One verified account core for owners and app users; invitations; owner admission; Google sign-in with the app's own client |
| [0005](0005-schema-sql-is-the-only-model-and-a-release-is-all-or-nothing.md) | `schema.sql` is the only model and the Kernel derives the change; release staging, rollback and recovery; WAL with kept connections |
| [0009](0009-file-bytes-go-through-one-store-and-the-index-stays-with-the-app.md) | Files belong to their uploader; quotas are installation settings; bytes go through one file store |
| [0010](0010-the-kernel-keeps-usage-and-signals.md) | Usage and Signals in the Kernel's own store; a mutation's guard |

## Modules, Routing & Integrations

| ADR | Decides |
| --- | --- |
| [0011](0011-the-kernel-runs-a-declared-schedule.md) | A mutation may declare a schedule that only the Kernel's timer runs |
| [0012](0012-email-leaves-through-one-queue-to-addresses-the-app-has-proved.md) | One persistent mail queue with limits; a mutation's notice to the contact email, the actor or the accounts its rows name |
| [0013](0013-http-routes-take-named-callers-and-calls-leave-through-the-kernel.md) | HTTP routes, callers, API keys, signature schemes and secrets; call actions the Kernel queues and sends |
| [0014](0014-an-app-answers-on-its-hostname-a-custom-domain-or-a-path.md) | `KONAE_DOMAIN` names the hosts; a custom domain proved by TXT; a path address on a shared origin the owner accepts |
| [0015](0015-an-app-turns-on-the-modules-it-uses.md) | `konae.json` holds state for modules with a switch; two tools manage each module |
| [0016](0016-public-pages-and-search-indexing.md) | Search listing (`seo`), canonical URLs, `<head>` cards, sitemaps, and row-backed page paths (`page`) |

## Functions, Builds & Storage

| ADR | Decides |
| --- | --- |
| [0006](0006-dist-is-the-publishing-contract-and-the-editor-builds-in-the-browser.md) | `dist/` is the publishing contract and its static rules; local browser draft preview |
| [0017](0017-typescript-functions-and-wasm-runner.md) | TypeScript Functions loaded on demand, bounded streaming IPC/7, worker limits, and StarlingMonkey Wasm + `deno_core` adapters |
| [0018](0018-s3-holds-the-confirmed-sqlite-history.md) | S3 installation storage, confirmed SQLite history, head ownership, read freshness and verified cache recovery |
| [0019](0019-konae-builds-the-reviewed-capsule.md) | Managed Linux builds in disposable guests for editor, agent, and CLI; immutable reviewed artifacts and publication provenance |
| [0020](0020-apps-open-on-demand-with-per-database-heads.md) | On-demand app opening, independent database heads, idle close and a bounded SQLite disk cache |
| [0021](0021-historical-copies-run-per-app-in-object-storage.md) | Split v3 recovery points and offline app restore, with proposed independent scheduling and server-side copying |
| [0022](0022-control-plane-and-sharded-kernel-nodes.md) | Proposed: separating the Konae control plane from sharded Kernel nodes with recoverable handoff of all four database heads |

The implementation plan for decisions and proposals 0020–0022 lists the reviewed changes, their delivery order, and the recovery tests each phase must pass. [Durable app scaling plan (Spanish)](../plans/escalar-apps-durables.md)

## Which record answers a question

| Question | ADR |
| --- | --- |
| What is an app, and what does the Kernel do without Konae? | 0001 |
| Who may open an app, and who may read a row? | 0002 |
| Which permission does a tool need, and which headers isolate hosted code? | 0002 |
| How does an account prove its email, sign in with Google, or enter as an owner? | 0003 |
| Why do the editor and an exported Kernel refuse the same statement? | 0004 |
| How does a schema change reach SQLite, and what happens if publish fails? | 0005 |
| What does `dist/` require, and how do local draft previews build? | 0006 |
| What does the build agent run, and where? | 0007 |
| What leaves with an app on export/import, and how do copies/restores work? | 0008 |
| Where do uploaded files live, and who may read one? | 0009 |
| What is counted in Usage and Signals? | 0010 |
| What runs on a schedule when nobody calls the app? | 0011 |
| Who may an app email, and how does the mail queue work? | 0012 |
| How do HTTP routes, webhooks, outbound calls, and secrets work? | 0013 |
| How does an app answer on a hostname, custom domain, or path? | 0014 |
| How are app modules enabled and configured? | 0015 |
| How do search indexing (`seo`), sitemaps, and row-backed page paths work? | 0016 |
| How do TypeScript Functions, streaming bodies, worker slots, and Wasm/Deno runners work? | 0017 |
| How does S3 storage confirm SQLite commits, handle startup/reads, and recover after disk loss? | 0018 |
| How do managed Linux builds produce and verify immutable Capsules for publishing? | 0019 |
| How do durable apps avoid idle S3 heartbeats, open app databases on demand, and bound open resources? | 0020 |
| How do historical copies and restores scale past a single global installation cut? | 0021 |
| How does Konae scale active app traffic horizontally across multiple Kernel nodes? | 0022 |

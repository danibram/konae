# Concepts

The words the docs, the editor and the Kernel use, grouped in the order you meet them while you build an app. `CONTEXT.md` at the root of the repository is the full glossary.

## The two halves

**Konae.** The platform where you make and manage apps: the editor, the build agent, owner accounts, the owner's MCP on `/mcp` and the project list.

**Kernel.** The server that runs apps. It answers Server Actions, keeps app accounts, files and Usage, and runs schedules, notices, routes and calls. Konae contains one. The `kernel` binary runs app folders with no Konae around it. The Kernel never opens an owner's records.

A copy moves a whole installation. An export moves one app.

## People

**Owner.** A person with a Konae account who makes and manages apps, in the editor or through the owner's MCP. An app folder carries no owner, so an export leaves the owner behind.

**App user.** A person with an account in one app. The Kernel keeps the account in the app's `data/identity.sqlite` and gives it no role. An app that needs an administrator keeps roles in its own table and checks them in SQL.

**Runtime Actor.** Whoever calls a published app: a visitor without a session, an app user, or a program holding an API key.

## The app and its files

**App folder.** Everything an app is, in one layout. It looks the same on a laptop, inside the Kernel and in an export. `konae init` writes it, `konae dev` serves it, and the Kernel keeps each app in one under `apps/<id>/`. It holds `konae.json`, `app/`, `dist/` and `data/`, plus generated files: `actions.d.ts`, `action-contract.md`, `AGENTS.md`, `compose.yaml`, `.env.example`, and the build files `package.json`, `tsconfig.json` and `scripts/`. [The architecture](./architecture.md#the-app-folder) shows every path.

**Capsule.** The sources you edit, the `app/` part of the app folder: pages, styles, scripts, `schema.sql`, `actions.json` and an optional `package.json`. See [The Capsule](./capsule.md).

**Project.** An app as the project list knows it: its ID, name, owner and the sources the editor saves. The ID names its app folder and its Deployment. An app published from a folder that the editor never saved is listed under Apps without editor files. The editor still opens its database, app accounts and activity.

**Server Action.** A named operation in `actions.json`, and the only way a page reaches the database. The Kernel checks who is calling against the action's access, then runs its one SQL statement. See [Server Actions](./server-actions.md).

**Build Artifact.** The static files in `dist/`, with a manifest of their paths and hashes. The Kernel checks it and serves it under its Content Security Policy.

**npm packages.** A Capsule can import a package by name once its `package.json` lists it with an exact version. The editor's build fetches it from esm.sh, `konae build` reads it from `node_modules`, and either way it goes into the app's bundle.

## The checks

**Validation Gate.** The editor's check of `schema.sql`, `actions.json` and the pages' entrypoint. A change must pass it before Apply. See [The Gate and the Kernel](./gate-and-kernel.md).

**Refusal.** What the Gate or the Kernel answers when the app's files break a rule: `{ code, message, hint }`. Both doors answer with the same code and sentence. `hint.fix` says who clears it: the Capsule, the owner or the operator.

**Schema change.** The change the Kernel works out between `schema.sql` and the live database. It does this at publish, at import and when the `kernel` binary starts an app folder. A new table, column or index applies on its own. A dropped table, a dropped column or a retyped column applies only after the owner confirms.

## The published app

**Deployment.** The published app on one installation. It has a generated hostname, an optional custom domain and path address, a visibility, a Signup Policy and a database. A publish replaces its Build Artifact and keeps its hostname and data. The owner [makes it private or public](./accounts-and-access.md#make-the-app-private-or-public) without publishing.

**Public Deployment.** Anyone can open it without signing in. A visitor can call actions declared `anonymous` and read files uploaded as public. Being public gives no access to private rows or files.

**Private Deployment.** Its pages, assets and runtime endpoint need an app session. An HTTP route still answers the callers it declares.

**Signup Policy.** Who may create an app account: Open, Allowlist or Invitation only. See [Accounts and access](./accounts-and-access.md).

**Sign-in methods.** How people sign in to the app: email and password, passkeys, or Google once the owner sets the app's own Google client. An app can also use [only passkeys](./accounts-and-access.md#passkeys-only).

**Invitation.** The owner's offer of an account in one app to one email. It travels as a link that works once, within seven days.

**Agent Credential.** A token an owner gives an agent. It has an expiry, a set of projects and some of the permissions `read`, `write`, `publish`, `manage_users` and `export_data`.

## As the app grows

These are declarations on a Server Action, or settings next to it. [Pick the smallest piece](./pieces.md) says which one fits a need.

**Guard.** A mutation's `"guard": "<message>"`. When the statement changes no row, the Kernel refuses the call with that message.

**Notice.** An email a mutation declares with `notify`. The Kernel queues it when the statement changes a row. It goes to the app's contact email, to the calling account, or to accounts a changed row names, and never to an address from the input.

**Contact email.** The address in `konae.json` where notices to `"owner"` go. The owner sets it in Settings > General or with `contact_email_set`.

**Schedule.** A mutation's `"schedule"`, such as `{ "every": "15m" }` or `{ "daily": "02:00" }` in UTC. Only the Kernel's timer runs it, and the mutation takes no input.

**Signal.** A named occurrence a Server Action records when it succeeds. Only the owner reads Signals.

**Usage.** The Kernel's daily totals for one Deployment, kept in `data/usage.sqlite`. Only the owner reads it.

**Callers.** The kinds of caller an HTTP route accepts: `signature`, `key` and `session`.

**Signature scheme.** How a route's signature is computed and where it travels: `konae` by default, or a provider's `hmac-body`, `timestamped` or `svix`.

**Signing secret.** A value the owner sets with `secret_set`, `konae secret set` or `kernel secret set`, for a route, a call or the Google client. It never travels in `actions.json`, a Build Artifact or an export.

**API key.** A token the owner issues for one Deployment so a program can call its routes and read its files. The Kernel keeps only its hash, and an import revokes it.

**Call action.** A Server Action of `"kind": "call"`. It declares one HTTP request, which the Kernel queues and sends from its own process.

**Outbox.** The calls a Deployment has queued. The owner reads it with `calls_read`.

**Custom domain.** A hostname the owner proves with a TXT record. One Deployment answers on it as its own origin.

**Path address.** `<domain>/p/<id>`, or `<domain>/p/<name>` once named. One Deployment answers there, on an origin it shares with every other path address.

**SDK module.** The part of a module that a page calls on `window.miniapp`, such as `auth`, `actions` or `files`. [The SDK reference](./sdk.md) is generated from its contract.

**Action Contract.** The generated description of a Capsule's Server Actions, in `action-contract.json` and `action-contract.md`. `konae conform` checks a backend against it.

## Taking the app elsewhere

**Export.** The app folder handed over with its database, accounts, files and Usage. It carries no owner, credential, signing secret, session or `.konae/`, and its API keys arrive revoked. The editor's Export, `konae export`, `konae pull` and `project_export` all make this same export.

**Import.** An export taken in. It goes into a new app with its first release, or into an existing app with `project_import` or `kernel import`, after a backup and never merging rows. `konae dev --reset` imports what `konae pull` exported.

**Maintenance.** A state in which a Deployment takes no writes. Its host shows a maintenance page, and its email, calls and schedule wait. To move an app without losing a write, put it in maintenance, export it and import it.

## Running an installation

These words matter only to whoever runs a Kernel or a Konae installation. `CONTEXT.md` defines each, and [Operate an installation](./operate.md) uses them: installation, operator, Kernel commands, runtime endpoint, owner's MCP, scratch copy, project list, installation home, account state, challenge, verification mode, setup key, invitation code, email job, sender preflight, copy and revocation record.

## Read next

- [The Capsule](./capsule.md)
- [Server Actions](./server-actions.md)
- [Accounts and access](./accounts-and-access.md)
- [Pick the smallest piece](./pieces.md)

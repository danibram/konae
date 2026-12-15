# Accounts and access

Your owner account lets you edit the app. To use a private app, you also need an account inside that app. The Signup Policy controls who can create one.

```mermaid
flowchart TB
  V["Open the app URL"] -->|Public| P["Load the page"]
  V -->|Private| S["Sign in to the app"]
  S --> P
  P --> A["Call a query"]
  A -->|Access denied| X["Refusal"]
  A -->|Access allowed| Q["SQL selects<br/>the rows"]
```

A public page can still show private data to a signed-in user. For example, anyone can open a public task list, but an `authenticated` query requires sign-in. Its SQL must filter by user ID to show only that person's tasks.

## Who is who

| Role | What it is |
| --- | --- |
| Owner | A person with a Konae account who edits a Project and manages its data, files, Usage and Deployment. Owners exist only in Konae, and an export leaves them behind. |
| Runtime Actor | Whoever calls a Deployment at runtime. It is an anonymous visitor, a signed-in app user, or a service holding an API key. |
| App user | A person with an account in one app. The Kernel keeps the account in the app's `data/identity.sqlite` and keeps no role for it. |

Server Actions decide what a Runtime Actor may do, and no Runtime Actor is ever an owner. Do not build a users table of your own that bypasses the Runtime Actor. Use the Signup Policy and either invitations or [passkey enrollment](#passkeys-only).

## Who may read a row

The app decides, in the statement and its bindings. A Server Action binds the caller with `{ "source": "actor", "field": "id" }`. `id` is the app user's ID or the API key's ID. It is null for a visitor and for a schedule's run.

```json
"items.list": {
  "kind": "query",
  "access": "authenticated",
  "statement": "SELECT id,title FROM items WHERE user_id=?1 LIMIT 50",
  "bindings": [{ "source": "actor", "field": "id" }]
}
```

Public visibility of a Deployment grants no database access. A signed-out visitor may call only Server Actions declared `anonymous`, and may list and read files marked public.

### Roles inside the app

Roles are rows in the app's own tables. An app that needs an administrator keeps a table such as `profiles(user_id, role)` and checks it in SQL against the actor's ID.

To keep an action to an app's administrators, join the actor's ID to the app's roles table in the statement, as the `members` template does with `WHERE (SELECT role FROM profiles WHERE user_id = ?1) IN ('admin', 'owner')`. Give a mutation a `guard` so a refused call says why.

The owner names the first administrator in one of three ways.

- **Ask the editor's agent.** The agent resolves the exact email with `app_users_list`, uses the account ID, asks for confirmation of the role change and reads the role back. An editable display name does not identify an account.
- **Run SQL in Data.** For example `UPDATE profiles SET role = 'owner' WHERE user_id = '<account id>';`, with the ID from Access > Users or `app_users_list`.
- **Run SQL from the CLI.** `bun run konae -- sql --dir <folder> --prod "<statement>"` runs the same statement.

## Public and private Deployments

- A Public Deployment opens its shell without signing in.
- A Private Deployment requires a signed-in Runtime Actor before anything loads or runs.

When the owner's request leaves access open for an app with accounts, `platform_guide` tells an agent to propose a private Deployment with the `invitation` signup mode.

## Signup Policy

The Signup Policy decides who may create an app account on one Deployment.

| Mode | Who may create an account |
| --- | --- |
| `open` | Anyone. |
| `invitation` | Nobody signs up. An invited person creates the account from the invitation link. |
| `closed` | Nobody signs up. Email accounts can still accept invitations. Passkey accounts require enrollment. |
| `allowlist` | Only exact emails or `@domain` entries, up to 100. A domain entry matches that exact domain, not its subdomains. Entering an address sends no invitation. |

Public Deployments start Open. A private Deployment starts Closed when its first release names no mode. The editor's deploy dialog preselects Invitation only for a private app, and `konae init` writes `invitation` into `konae.json`, so a first release from either door names it. After that, a republish never changes it, except that republishing a public app as private turns Open into Closed.

The owner changes it in the editor's Users view, or with `module_set` on `auth`, which needs the `manage_users` permission. An app folder published with the CLI takes its first release's policy from `signupPolicy` in `konae.json`.

In local verification mode, Konae does not verify email addresses. Whoever signs up first with a listed address gets that account. Use Closed for apps that hold private data, or require verification.

## Passkeys only

Choose **Passkeys only** on the first private deployment. For an existing private app, open **Access > Users** and choose **Switch to passkeys**. The app must have no accounts or pending invitations. Turn off any shared path first. This choice closes signup. The Kernel refuses invitations, password and Google sign-in, email recovery and **Open as**.

1. In **Access > Users**, check the app hostname, enter a display name and choose **Register passkey**. The app stays locked while the account is pending.
2. Open the link yourself or send it privately to the intended user. Anyone with the link can enroll for that account for ten minutes. Opening it does not sign anyone in. **Replace enrollment link** cancels the previous link.
3. On the app host, choose **Create passkey** and confirm on the device. Refresh the account list to see the credential. When the session ends, **Sign in with a passkey** returns the user to the page they requested. Try this on the published app or in [local development](./cli.md#dev). The editor preview has no app hostname.

Two people can share a display name. Use the account ID for permissions, including the `actor.id` filter on private rows. The account receives no email.

### Keep a second way in

Open `/_konae/passkeys` on the app host. **Add another passkey** first asks for an existing one, then asks where to store the new one. In **Access > Users**, **Revoke** ends that account's sessions and cancels outstanding enrollment links. Revoking the last usable passkey locks the account.

For a lost device or a [new hostname](./reference/export-and-import.md#moving-passkeys), choose **Reset access**, enter the account ID and confirm your Konae password. With Clerk, sign in again first. This lets the owner take over the account. It revokes all old passkeys and issues a new enrollment link for the same ID, rows and files. A suspended account stays locked. Delegated credentials cannot request a link.

## Sign in with Google

Apps with email accounts keep password sign-in. The owner can add Google for one app, with that app's own Google OAuth client. The installation holds no Google client.

1. Make a Web application client in your Google Cloud console.
2. Set its two halves as the signing secrets `google_client_id` and `google_client_secret`. Use one of these:
    - `secret_set` with `use: "google"`.
    - `konae secret set <name> --dir <folder>`, which reads the value from stdin and gives these two names use google.
    - The editor's Access > Users view.
3. Register the redirect URIs under `modules.auth.current.redirectUris` from `modules_read` in that client.
4. Set `auth`'s `signInMethods` option to `["password", "google"]` with `module_set`, which needs `manage_users`.

A Google sign-in reaches the app account with the same email. For an email with no account, the Signup Policy decides as it does for a password. Password stays on, so every account keeps a way back in. An export carries the setting and the accounts but never the client, so on another installation the owner sets the two secrets again. [The reference](./reference/accounts.md#sign-in-methods) states every rule and refusal.

## Invitations

An invitation offers one email an account on one Deployment. The link lasts seven days. Accepting it sets the password and activates the account, and the Kernel rechecks the Signup Policy and the account's state in the same transaction.

- `app_invitations_create` sends the email. Call it only when the owner asked for those invitations.
- Check `mail_status` first. Inviting needs `sending: true`.
- With `KONAE_MAIL_TRANSPORT=development`, as on `bun run dev:local`, no email leaves the server. `mail_status` reports `delivery: "local-mailbox"`, and each new or resent invitation answers `delivery: "local-mailbox"` with its `acceptUrl` once, for the owner to pass on. A retry with the same `idempotencyKey` answers `queued` without the link. On `konae dev`, `kernel invite` answers the same way.
- `app_invitations_list` shows each status. `app_invitation_resend` sends a new link. `app_invitation_revoke` ends one.

An invitation never changes an active account's password or resumes a suspended one. An export and a restore keep the invitation as history without its link, and the owner resends it.

## Suspending and resuming

An app account is in one of three states. Only an active account gets a session.

| State | Meaning |
| --- | --- |
| `pending` | The account awaits email confirmation, an invitation or passkey enrollment. |
| `active` | The account can sign in. |
| `suspended` | The owner ended its sessions with `app_user_suspend`. Its ID and rows stay. |

- A pending account that signs in with its password or with Google is told to confirm its email first, or that an invitation waits for it.
- A wrong password answers `Email or password is incorrect.` In a browser that signed up with that email, it adds a hint to open the confirmation link.
- When the installation sends no email, both answers say the link is in the `mailbox.jsonl` file on its server, never that it was sent.
- `app_user_resume` returns a suspended account to `active` if it ever verified, otherwise `pending`.
- `app_users_list` shows each account's state and whether it verified its email.

## Entering as a user

In an app with email accounts, the owner can see the app as one of its people. **Open as**, beside an active account in the editor's Access > Users view, calls `app_user_enter`. It opens a link on the app's own address that works once, for two minutes, and signs that tab in as the account.

- The owner's audit log records who entered as whom.
- The session is marked, so Usage and Signals do not count what it does as that person. Its writes are real rows of that account.
- Only the owner's own browser session can ask for a link. An agent's credential cannot.
- Outside Konae the same function is `kernel enter <email>` on the machine, and the Kernel's log records it.

## Credentials for agents

An Agent Credential grants no Runtime Actor identity. Its permissions are `read`, `write`, `publish`, `manage_users` and `export_data`. Only `manage_users` lists, suspends and invites app accounts or changes a Signup Policy. See [MCP tools and guide topics](./mcp-tools.md).

## Read next

- [Invite people](./guides/invite-people.md)
- [Server Actions](./server-actions.md)
- [MCP tools and guide topics](./mcp-tools.md)
- [Concepts](./concepts.md)

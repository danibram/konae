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
- **Run SQL in Data.** For example `UPDATE profiles SET role = 'owner' WHERE user_id = '<account id>';`, with the ID from Settings > Access > Users or `app_users_list`.
- **Run SQL from the CLI.** `bun run konae -- sql --dir <folder> --prod "<statement>"` runs the same statement.

## Public and private Deployments

- A Public Deployment opens its shell without signing in.
- A Private Deployment requires a signed-in Runtime Actor before anything loads or runs.

When the owner's request leaves access open for an app with accounts, `platform_guide` tells an agent to propose a private Deployment with the `invitation` signup mode.

## Make the app private or public

**Settings > Access > Rules** changes who can open a published app. The change applies at once and needs no deploy.

- **Private** puts Konae's sign-in page in front of the app. Nothing loads until the person has a session. The app itself does not change: its files, rows and accounts stay as they are.
- **Public** serves the page to everyone. If the app needs accounts for part of what it does, it calls `miniapp.auth.signIn()`, which opens Konae's sign-in page.

Going private turns **Open** signup into **Invitation only**, so nobody lets themselves in. You can set it back to Open afterwards. A deploy, an import or a restored backup can also make a public app private, but none of them opens a private one. That way an old copy of the folder cannot expose the app.

Agents send `"visibility": "private"` in `module_set` on `auth` and read it back in `auth.current.visibility`.

## Where people land after they sign in

A private app shows Konae's sign-in page at the address the person opened, and returns them to it with any method. A link to `/_konae/login` can name a page of the app, as in `/_konae/login?returnTo=%2Fnotes.html`. An address outside the app opens the front page instead. The part after `#` stays in the browser. Google drops it, so only a client route such as `#/notes/12` survives a Google sign-in. Konae's pages for emailed links always continue to the front page, because anyone can ask for a recovery email to somebody else's address.

## Draw your own access pages

A public app shows Konae's pages for signing in, accepting an invitation and choosing a password. To use the app's design, add any of these files to its sources:

| File | Replaces |
| --- | --- |
| `pages/auth/sign-in.html` | The sign-in and signup page |
| `pages/auth/invitation.html` | The page an invitation link opens |
| `pages/auth/password.html` | The page that asks for a recovery link, confirms an email and sets a new password |

The pages call `miniapp.auth`, and Konae keeps the accounts, the sessions and the rules. [Draw your own access pages](./guides/draw-your-own-access-pages.md) has the three files and the script to copy. [The SDK reference](./sdk.md#app-accounts-auth) lists each call and what it can refuse.

Links in emails keep working when you add or remove a page. A private app always shows Konae's pages, because nothing of the app loads before a person signs in.

## How long people stay signed in

Using the app keeps the session alive. It ends after seven days without use, when the person signs out, when the password is reset, or when the owner suspends the account. **Open as** sessions never renew.

## Signup Policy

The Signup Policy decides who may create an app account on one Deployment.

| Mode | Who may create an account |
| --- | --- |
| `open` | Anyone. [Accounts with only a passkey](#let-people-sign-up-with-only-a-passkey) need the owner's permission as well. |
| `invitation` | Only people the owner invites. Each one creates the account from their link. |
| `allowlist` | Only exact emails or `@domain` entries, up to 100. A domain entry matches that exact domain, not its subdomains. Entering an address sends no invitation. |

Every new Deployment starts with Invitation only, public or private. On a public app this changes nothing for a visitor, who still opens it without an account. After the first release, a publish keeps the policy. The one exception is making a public app private, which turns Open into Invitation only.

Konae 0.28.0 and earlier also had `closed`. It is read as `invitation`.

The owner changes it in **Settings > Access > Users**, or with `module_set` on `auth`, which needs the `manage_users` permission. An app folder published with the CLI takes its first release's policy from `signupPolicy` in `konae.json`.

In local verification mode, Konae does not verify email addresses. Whoever signs up first with a listed address gets that account. Use Invitation only for apps that hold private data, or require verification.

## Let people sign up with only a passkey

By default, the owner creates each account that has no email. To let anyone create their own:

1. Open **Settings > Access > Users** on a published app.
2. Set **Who can create an app account** to **Open**.
3. Turn on **Let people create an account with only a passkey** and save. This also turns on passkeys.

The app's sign-in page at `/_konae/login` then asks new people for a name and creates the passkey on their device. The account starts active, with a stable ID and no email. Two people can choose the same name, so check permissions by account ID.

Agents send `"signupPolicy": {"mode": "open", "allowlist": [], "passkeys": true}` in `module_set` on `auth`, with `passkey` among `signInMethods`. On a Kernel that runs without the editor, turn on passkeys first and use `kernel signup-policy open --passkeys`. The same command without `--passkeys` turns the option off.

Konae cannot tell whether two of these accounts belong to the same person, because nothing proves an email. If someone loses every passkey, only the owner can [reset the account](#recover-a-lost-passkey). Konae refuses new accounts of this kind once the app's account database holds 32 MiB, half its limit. That leaves room for sign-ins. An app account cannot be deleted, so passkeys have to stay on after the first person joins this way, and the app cannot turn on a shared path address.

Changing signup to another mode, or making the app private, turns the option off. Existing accounts keep working.

## Manage passkeys in App accounts

Open **Settings > Access > Users > App accounts** on a published app. Passkeys need the app's own HTTPS hostname. Turn off shared paths first. The editor preview cannot register a key.

### Register the first passkey

1. Choose **Create user**. Enter a display name and, optionally, an email address.
2. Choose **Create user and register passkey**. If passkeys are off, the button offers to turn them on for the app.
3. Have the person scan the QR code on their phone, open the link on this device or use **Copy link** to share it privately. Anyone with the link can enter the account after registering a passkey. The link works once within seven days.
4. On the phone, choose **Create passkey** and confirm on the device. The app opens under the new account. The phone needs no prior sign-in.

If the account already appears in the list, open **Passkeys** beside it. Choose **Create first passkey** or **Replace enrollment link**. This keeps the same account ID and cancels earlier invitations and password setup links. **Cancel link** leaves the account pending.

A direct link works without a mail service. The owner approves the account, but the email address remains unverified. To prove the address during signup, choose **Send invitation** instead. The recipient can accept by passkey if the app offers one.

### Add a passkey to an existing account

Choose **Passkeys > Add passkey**. The person opens the link and signs in to the matching account if needed. The link works once within ten minutes. An **Open as** session cannot register a key.

A user can also open `/_konae/passkeys` or call `miniapp.auth.managePasskeys()`. Confirm the app password or use an existing passkey. Removing a key ends all sessions for that account. If the installation cannot send email, confirm the app password to remove the last passkey. People who rely on passkeys alone must add another one first.

On a public app, link to `/_konae/login` from the part that needs an account. Visitors can still open the app without signing in. Check permissions in Server Actions using the account ID. For example, a dictionary can let anyone study while only its editors can publish changes.

The first passkey adds a button to the sign-in page. It keeps existing sign-in methods and signup rules. Two people can share a display name. Use the account ID for permissions, including the `actor.id` filter on private rows. The account keeps its ID and files whichever method the user chooses.

### Passkeys only

For a family app, select **Private** and **Passkeys only**. After deployment, choose **Create my account and enter** to make your own app account. This leaves your editor login separate. In **Settings > Access > Users**, choose **Create user** for each additional account. Each person scans their own QR code or opens their link and confirms on their device.

Choose **Passkeys only** on the first deployment to keep passwords and Google sign-in off. For an empty app, choose **Use passkeys only** in **Settings > Access > Users**. You can also invite people by email if the installation sends mail. Their link creates a passkey and never asks for a password. Signup is then either **Invitation only**, where you choose each person, or **Open**, where anyone creates an account with a passkey. The Kernel refuses to remove password sign-in while any account or unexpired pending invitation exists. An account without email cannot use passwords, Google or **Open as**, even when other people in the app use them.

### Keep a second way in

Open `/_konae/passkeys` on the app host. **Add another passkey** first asks for an existing one, then asks where to store the new one. In **App accounts > Passkeys**, **Revoke** ends that account's sessions and cancels outstanding enrollment links. Revoking the last usable passkey locks anyone who relies on passkeys alone.

### Recover a lost passkey

After a lost device or a [change of hostname](./reference/export-and-import.md#moving-passkeys), keep the original account ID so the person keeps access to their rows and files. Open **Settings > Access > Users** and choose **Passkeys** beside the account.

| Account | What to do |
| --- | --- |
| Accepted email invitation in a passkeys-only app | Choose **Reset access**, then **Revoke all and issue link** after confirming the ID. |
| No email, or an account created with a passkey and no password | Choose **Reset access**, then **Revoke all and issue link** after confirming the ID. |
| Account with a password | Ask the person to sign in or recover their password, then add a passkey. |
| Invitation still waiting for acceptance | Resend the invitation or choose **Create first passkey**. |
| Suspended | A reset cannot lift a suspension. |

To reset access, enter the account ID and confirm your Konae password. With Clerk, sign in to Konae again and complete the reset within five minutes. A delegated credential cannot issue the link.

Older mixed-method apps may offer only email recovery for accounts that accepted an invitation with a passkey. The old account record does not distinguish those accounts from password accounts.

A reset revokes the old passkeys, signs the person out and cancels earlier links. Anyone with the new link can take over the account. Share it privately with the intended person. It works once for ten minutes. If it expires, reset the same account again. The account stays pending until the person registers a replacement.

## Sign in with Google

An app that offers Google sign-in also offers passwords. The owner can add Google for one app, with that app's own Google OAuth client. The installation holds no Google client.

1. Make a Web application client in your Google Cloud console.
2. Set its two halves as the signing secrets `google_client_id` and `google_client_secret`. Use one of these:
    - `secret_set` with `use: "google"`.
    - `konae secret set <name> --dir <folder>`, which reads the value from stdin and gives these two names use google.
    - The editor's Settings > Access > Users.
3. Register the redirect URIs under `modules.auth.current.redirectUris` from `modules_read` in that client.
4. Set `auth`'s `signInMethods` option to `["password", "google"]` with `module_set`, which needs `manage_users`.

A Google sign-in reaches the app account with the same email. For an email with no account, the Signup Policy decides as it does for a password. Password stays on, so every account keeps a way back in. An export carries the setting and the accounts but never the client, so on another installation the owner sets the two secrets again. [The reference](./reference/accounts.md#sign-in-methods) states every rule and refusal.

## Invitations

An invitation offers one email an account on one Deployment. The link lasts seven days. The person accepts with any method the app offers: a password, Google or a passkey. Accepting activates the account, and the Kernel rechecks the Signup Policy and the account's state in the same transaction.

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

When the app offers passwords, the owner can enter as an active user with an email address. Passkeys-only apps disable **Open as**, even for people who joined by email. **Open as**, beside an active account in the editor's Settings > Access > Users, calls `app_user_enter`. It opens a link on the app's own address that works once, for two minutes, and signs that tab in as the account.

- The owner's audit log records who entered as whom.
- The session is marked, so Usage and Signals do not count what it does as that person. Its writes are real rows of that account.
- Only the owner's own browser session can ask for a link. An agent's credential cannot.
- Outside Konae the same function is `kernel enter <email>` on the machine, and the Kernel's log records it.

## Credentials for agents

An Agent Credential grants no Runtime Actor identity. Its permissions are `read`, `write`, `publish`, `manage_users` and `export_data`. Only `manage_users` lists, suspends and invites app accounts or changes a Signup Policy. See [MCP tools and guide topics](./mcp-tools.md).

## Read next

- [Invite people](./guides/invite-people.md)
- [Draw your own access pages](./guides/draw-your-own-access-pages.md)
- [Server Actions](./server-actions.md)
- [MCP tools and guide topics](./mcp-tools.md)
- [Concepts](./concepts.md)

# Accounts and sign-in

This page states the tools, routes and answers for app accounts: who may sign up, how people sign in and prove an email, and where roles live.

Each app decides these for itself. The host does not replace them. For the tasks, start at [Accounts and access](../accounts-and-access.md) or [Invite people](../guides/invite-people.md).

| Section | Tools and routes |
| --- | --- |
| [Signup policy](#signup-policy) | `module_set` and `modules_read` on `auth` |
| [Sign-in methods](#sign-in-methods) | `signInMethods`, the Google client and its callbacks |
| [Users and invitations](#users-and-invitations) | `app_users_list`, `app_user_suspend`, `app_user_resume`, `app_user_verify`, `app_user_send_verification`, `app_user_enter` and the `app_invitations` tools |
| [Verified accounts](#verified-accounts) | The `/_konae/auth/` routes and the runtime account tools |
| [Owner signup](#owner-signup) | `POST /_konae/owner/signup` and `GET /_konae/owner/config` |
| [Account email](#account-email) | `mail_status` and the mail queue |
| [Roles inside an app](#roles-inside-an-app) | A role column in the app's own table |

A `deploymentId` is the app's ID. It is the same value as its `projectId` and the `id` in `konae.json`, because an app keeps one ID for its folder, its project and its Deployment.

## Signup policy

Each Deployment has a Signup Policy that decides who may create an app account. `module_set { projectId, module: "auth", options: { signupPolicy } }` needs `manage_users`, and `modules_read` needs `read`.

| `mode` | Who may create an account |
| --- | --- |
| `open` | Anyone. |
| `invitation` | Only people the owner invites, from their link. Pending invitations stay acceptable when the owner leaves Open, so revoke the ones that should end. |
| `allowlist` | Only exact emails or `@domain` entries, up to 100. A domain entry matches that domain and not its subdomains. Listing an address sends no invitation. |

A new app starts with `invitation` when its first release names no policy. An imported package that names none keeps the earlier default, which is `open` for a public app and `invitation` for a private one. `closed` is the name Konae 0.28.0 and earlier used for the same rule, and every door still reads it as `invitation`.

A first release may set any mode in `initialSignupPolicy` with `publish`. The Kernel installs it before the app serves a request. `initialSignupPolicy` on a republish answers `Portable state can only be imported on the first deployment.`

A republish keeps the policy. The one exception is a public app republished as private, which turns Open into Invitation only and ends passkey-only signup.

The editor's Deploy dialog sends `initialSignupPolicy` on a first publish. After that it shows the current policy read-only. The owner changes it in **Settings > Access > Users**.

When the owner's request leaves access open for an app with accounts, an agent proposes private and `invitation`.

## Visibility

`module_set { projectId, module: "auth", options: { visibility } }` takes `public` or `private`, needs `manage_users` and applies at once. `private` needs `auth` on, which the same call can set with `on: true`. Unless the call also names a `signupPolicy`, going private turns Open into Invitation only. `modules_read` answers the live value in `auth.current.visibility`. It is not part of `auth.state`, and `konae.json` refuses it under `modules.auth`.

A publish, an import or a restored backup can make a public app private. None of them opens a private one: the app stays private, and the receipt says so in `manifest.visibility`.

## Sign-in methods

The `auth` module's `signInMethods` option defaults to `["password"]`. An app can add Google after configuring its client. On a public or private app with Auth on and an isolated hostname, append `"passkey"` to either list to add passkeys. An app can choose `["passkey"]` alone when signup is `invitation`, or `open` with `passkeys: true`. [Changing methods](../guides/manage-modules.md#choose-passkeys) needs `manage_users`.

### Passkey accounts

`modules_read` reports the selected address in `auth.current.passkeyOrigin`. The app uses that exact hostname as the WebAuthn relying party ID. Use HTTPS or a separate development host under `.localhost`. The Kernel checks the request origin, browser transaction, signed response and account state. A challenge lasts three minutes.

Users can manage keys in their own session after confirming their password or signing in with Google or a passkey within five minutes. Users who depend on passkeys must keep one for the current host. Support sessions cannot do this.

The owner's editor session can issue an [enrollment link](../accounts-and-access.md#manage-passkeys-in-app-accounts) with or without an email address. A first link opens without a session and preserves the account ID. An addition link requires the account's own session at both registration steps. The app checks whether the current session matches before offering registration.

`app_users_list` reports `canEnrollPasskey` for first enrollment, `canAddPasskey` for an addition and `canResetPasskeys` for [owner recovery](../accounts-and-access.md#recover-a-lost-passkey). The Kernel checks eligibility again when the owner acts. A reset leaves `verified` unchanged and sets `state` to `pending` until registration. An unaccepted invitation can switch to first enrollment. Suspended accounts cannot reset. A reset requires the account ID and fresh owner authentication. The Kernel records the actor, operation, account ID and time in `passkey_audit`. It stores a hash of the enrollment secret.

Email verification settings leave accounts without email unchanged. Suspension closes sessions and cancels enrollment. For accounts without email, resume returns an account with a remaining credential to active status and one without a credential to pending status.

### The app's Google client

Each app has its own Google client. The owner makes it as a Web application client in their own Google Cloud console. Then the owner sets it as two signing secrets with `secret_set { projectId, name, value, use: "google" }`, named `google_client_id` and `google_client_secret`.

Those names take only `use: "google"`. Konae never returns the values, and no route or call reads them.

`modules_read` answers `auth.current.googleClient { clientIdSet, clientSecretSet }` and `auth.current.redirectUris`, the callbacks to register in that client:

- `<app address>/_konae/auth/google/callback` on the generated host;
- the same on a verified custom domain;
- `<domain>/p/<id>/_konae/auth/google/callback` while the path address is on. The name address uses this callback too, so a rename leaves it working.

**Settings > Access > Users** in the editor shows the same redirect URIs, the two fields and the switch.

| Situation | Answer |
| --- | --- |
| Google sign-in on the installation's home address, which has no callback | "Google sign-in does not run on the installation's home address. Open this app on its own address to continue with Google." |
| `module_set` turns on `google` while either half is unset | "Set this app's Google client ID and client secret before turning Google on." |
| `secret_delete` on either half while Google is on | Refused |

### The Google flow

The flow stays on the app's host.

1. `/_konae/auth/google/start` records state, nonce, PKCE verifier, Deployment and origin behind a cookie. It sends the browser to Google.
2. `/_konae/auth/google/callback` takes the flow once, on the same Deployment, origin and browser. It exchanges the code with the app's client.
3. The callback checks the ID token: Google as issuer, the app's client as audience, expiry, the nonce, a key from Google's JWKS and a verified email.
4. It opens the app's own session.

### Which account Google reaches

A Google sign-in reaches the app account with the same email, compared without case. It does not matter whether that account was made with a password or with Google.

Google proves only an address it manages, which is a `gmail.com` address or one whose Workspace domain the token names in `hd`. Any other address answers "This Google account uses an email address Google does not manage, so it cannot sign in here. Sign in with email and password."

| Account | What happens |
| --- | --- |
| Suspended | Refused |
| Pending | Keeps waiting for its link |
| Active, with an email nobody proved, as local verification allows | Goes to the person Google vouches for. Its password and sessions stop working |
| No account for the email | The Signup Policy decides, as it does for a password |

An account created through Google has no password until recovery by email sets one.

### Google sign-in after a move

An export carries `signInMethods` and the accounts, never the client. On another installation the owner sets the two secrets again and registers that host's redirect URI. Until then the sign-in page offers only email and password, and `modules_read` returns a `notice` under `auth.current`.

## Users and invitations

These tools take a `projectId` and need `manage_users` and the project grant. Each writes an audit row naming the Deployment.

| Tool | Arguments | Result |
| --- | --- | --- |
| `app_users_list` | `userId`, `limit` (1 to 100, default 50), `cursor`, `state` | `{ users: [{ userId, email, displayName, name, passkeys, canEnrollPasskey, canAddPasskey, canResetPasskeys, enrollmentId, enrollmentExpiresAt, state, verified, verifiedAt, emailVerified, ownerVerifiedAt, needsPassword, setupId, verificationId, pendingInvitationId, createdAt, credentials? }], nextCursor }`. Email accounts sort by email. Accounts without email sort by ID, have null `email` and `verifiedAt`, and list each credential's `id`, `rp`, `created`, `used` and `revoked`. |
| `app_user_suspend`, `app_user_resume` | `userId` | `{ userId, email, state }`. Suspension ends sessions and open links and keeps the ID, password and rows. Resume returns `pending` for an unfinished passkey enrollment or reset with no usable credential, even if the owner approved the account. |
| `app_user_verify` | `userId`, `email`, optional `replaceSetupLink` | Activates the account without email. Share the one-time `setupUrl` privately if the person needs a password. Replace the link only while `needsPassword` is true. |
| `app_user_send_verification` | `userId`, `email` | Sends a verification link for a pending account or a password recovery link for an active account. Resend a pending invitation through `app_invitation_resend` instead. |
| `app_user_enter` | `userId` | `{ userId, email, url, expiresAt }`. `url` is `/_konae/enter#entry=<token>` on the app's host and signs the browser that opens it in as that active account, once, within two minutes. Needs the owner's own browser session. Passkeys-only apps refuse this operation. The audit row names the account, and Usage and Signals do not count the session. |
| `app_invitations_create` | `emails` (1 to 50), `idempotencyKey` (8 to 128 characters) | `{ policy, results: [...] }`, one per distinct address: `invited` with `invitationId`, `expiresAt`, `acceptable` and `delivery`; `already-invited` with the pending `invitationId`; `already-member`; `suspended`; or `invalid-email`. |
| `app_invitations_list` | `limit`, `cursor` | `{ invitations: [{ invitationId, email, status, invitedBy, createdAt, expiresAt, acceptedAt, revokedAt, delivery, sends }], nextCursor }`, newest first. |
| `app_invitation_resend` | `invitationId`, `idempotencyKey` | A new seven-day link for a pending invitation; the earlier link stops working. Refused for an accepted or revoked invitation and for an active or suspended account. |
| `app_invitation_revoke` | `invitationId` | Ends a pending invitation. Revoking twice answers the same; an accepted invitation is refused. |

Both verification tools require the owner's browser session and a password-enabled app. They refuse suspended users. Check the result with `app_users_list`. The `verified` flag includes owner approval. Only `emailVerified` tells you the person proved control of the mailbox. The owner setup link expires after 30 minutes and works once.

The editor's Settings > Access > Users calls the same tools with the owner's session. It reuses one idempotency key when a batch is retried. While `mail_status` reports `sending: false`, it turns invite and resend off and shows the reason.

### Sending invitations

An invitation sends email, so an agent calls `app_invitations_create` only when the owner asked for those invitations.

The subject names the inviting owner's email and the app, such as `owner@example.com invited you to Tasks`. An owner who signs in through Clerk has no email in Konae, so the subject names only the app, `You are invited to Tasks`. No text from the call reaches the message.

Without a mail transport the call refuses before creating anything.

A retry with the same `idempotencyKey` from the same owner returns the first answer, kept seven days, and sends nothing. The same key with other arguments is refused.

`acceptable` is false only when an Allowlist leaves the address out.

### Invitation status and delivery

`status` is `pending`, `expired`, `needs-resend`, `already-member`, `accepted` or `revoked`.

- `needs-resend` means the link is gone, because the invitation came through a copy or its account was suspended.
- `already-member` means the address became an active account another way.

| `delivery` | Meaning |
| --- | --- |
| `queued` | The mail transport took the message. It says nothing about the inbox |
| `failed` | The mail transport refused it |
| `not-sent` | Nothing left this installation |

A tighter policy blocks new accounts only. A refused signup gets the same answer whether signup is by invitation or the address is not listed.

Under local verification nobody proves an email, so whoever signs up first with a listed address gets that account. Use Invitation only for an app that holds private data, or require verification.

## Verified accounts

`KONAE_ACCOUNT_VERIFICATION=required` requires email confirmation for signup with an email address. An owner may also activate an app account with `app_user_verify`. This does not confirm the email address. The default `local` keeps unverified signup for development. [Operate an installation](../operate.md#verified-accounts) covers the switch.

In required mode, signup takes only an email. The person chooses the password on the page the link opens.

An account is `pending`, `active` or `suspended`. Only an active one gets a session. An app session ends after seven days without use. Using the app renews it at most once a day, and an **Open as** session never renews. An owner's session in the editor does not renew. It ends seven days after sign-in, or after one hour with Clerk. An account holds at most 20 sessions, and a sign-in past that ends the oldest.

An email is a plain `local@domain`: one `@`, a dotted domain, and no spaces, control characters or any of `<>()[],;:\"`. Anything else answers `Enter a valid email address.`

### Links

An emailed challenge has a purpose, `verification`, `recovery` or `invitation`, and a scope, the owners or one Deployment. The Kernel keeps only its SHA-256 hash.

| Link | Expires after |
| --- | --- |
| Verification | 24 hours |
| Invitation | Seven days |
| Recovery | 30 minutes |
| First passkey with or without email | Seven days |
| Passkey added to an account, or a reset | Ten minutes |

A link works once. A new link for the same purpose replaces the earlier one.

Links carry the token in the fragment, `#verification=`, `#recovery=` or `#invitation=`, so it reaches no server log. Opening a link changes nothing until the person posts the form.

### Routes

| Route | Host | Body | Result |
| --- | --- | --- | --- |
| `GET /_konae/auth/options` | app | | 200 `{ "result": { "password", "google", "passkey", "signup", "emailSignup", "passkeySignup", "verifiesEmail" } }`. 404 while auth is off. |
| `POST /_konae/auth/signup` | app | `{ "email" }` | 202 `{ "result": { "status": "link-sent" } }` for every email, with the signup hint cookie. 403 when the policy refuses. |
| `POST /_konae/auth/verify` | app | `{ "token", "password" }` | 200 with the app session cookie. Under Invitation only, or for an email no longer listed, 403 and the link stays usable. |
| `POST /_konae/auth/recover` | app | `{ "email" }` | 202 for every email. An active account gets a recovery link, a pending one a new verification link, others nothing. |
| `POST /_konae/auth/reset` | app | `{ "token", "password" }` | 200 with a new session; every earlier session ends. |
| `GET /_konae/account` | app | | The page links open. Without a token it offers recovery. |
| `GET /_konae/invitation` | app | | The page an invitation link opens. It changes nothing. |
| `POST /_konae/auth/invitation` | app | `{ "token" }` | 200 `{ "result": { "email", "app", "status" } }` with `status` `new-account`, `existing-account` or `signup-closed`. Reads only. |
| `POST /_konae/passkeys` with `purpose: "invite"` | app | `{ "token" }`, then `{ "credential" }` | The passkey way to accept. The first call answers the challenge, the second the app session cookie. It checks the same rules as `accept` at both steps, and creates the key, the account and the session in one transaction. |
| `POST /_konae/auth/accept` | app | `{ "token", "password" }` | 200 with the app session cookie. One transaction consumes the token, rechecks the policy and the account, sets the password and activates the account. 403 under an Allowlist without the address and for a suspended account, 409 for an active one. Every refusal keeps the token usable. |
| `POST /_konae/owner/signup` | editor | `{ "email", "code" }`, or `"setupKey"` for the first owner | See [owner signup](#owner-signup). |
| `POST /_konae/owner/verify`, `/_konae/owner/reset`, `/_konae/owner/recover` | editor | as above | The owners' scope. Links open `/_konae/owner/login`. |

| Request | Status |
| --- | --- |
| A used, expired, replaced, revoked or wrong-purpose token | 410 |
| A suspended account | 403 |
| A weak password | 400, before the token is read |
| Signup or recovery without a mail transport | 503 |

### The signup hint cookie

Every 202 from an app signup, over HTTP or `auth_signup`, sets an `HttpOnly` cookie. It is `konae_signup`, or `__Host-konae_signup` on HTTPS, and holds the SHA-256 of the Deployment ID and the email typed.

A failed `POST /_konae/auth/login` still answers 401. When the request carries that cookie for the email typed, the message is `Email or password is incorrect. If you signed up with this email in this browser, open the link we emailed to choose your password first.` Without it the message is `Email or password is incorrect.` The hint depends on the cookie alone, so it tells nobody which addresses have accounts.

### Runtime account tools

The runtime tools `auth_signup`, `auth_verify`, `auth_recover` and `auth_reset` run the same flows for the app on the request's host.

A signed-out visitor may call them on a public or a private app. On a private app they are the only tools a signed-out caller reaches.

In local mode `auth_signup` also takes `password` and signs in at once. A tool that signs someone in sets the session cookie and never returns a token.

## Owner signup

`POST /_konae/owner/signup` takes `{ "email", "code" }`. Local mode adds `"password"`. The first owner sends `"setupKey"` instead of the code.

One transaction consumes the code and creates the account. In required mode the account is pending, with a verification link. In local mode it is active, with a session.

A code for an email whose account is active or suspended is consumed, creates nothing and gets the same 202. When both `code` and `setupKey` arrive, the code decides.

| Request | Status | Message |
| --- | --- | --- |
| A used, expired, revoked, unknown or mistyped code | 403 | `This invitation code is not valid. It may be mistyped, expired, revoked or already used.` |
| The setup key once a code or another account exists | 403 | `An invitation code is required to create an owner account. Ask the operator of this installation for one.` |
| A wrong setup key while it can still create the first owner | 403 | `A valid installation setup key is required to create the first owner.` |

An MCP client that starts OAuth while the owner is signed out sends them to `/_konae/owner/login?returnTo=/oauth/authorize?...`. Konae keeps `returnTo` only when it starts with `/oauth/authorize?` and fits in 4096 bytes. It puts `returnTo` in the verification link, so the person lands back on the consent screen after choosing a password.

### What the owner page reads

`GET /_konae/owner/config` tells the owner page what to show.

| Field | Value |
| --- | --- |
| `"admission"` | `"setup-key"` while the key can still create an account, and `"code"` otherwise |
| `"editor"` | `true` when Konae serves the editor on the request host. The owner page uses this value to show the link to the project list. |
| `"mailToFile"` | `true` under `KONAE_MAIL_TRANSPORT=development`, so the page says a link was written to the mailbox file instead of sent |
| `"defaultSetupKey"` | The development key on a local installation that still runs with it, so the page can fill it in. `null` everywhere else |

## Account email

Account links and every [notice](./usage-and-signals.md#notices) leave through the queue in `konae.sqlite`. [Operate an installation](../operate.md#account-email) lists the transports, their variables and the limits.

A refused request stores nothing. 503 means no transport, or a sender the preflight refused. 429 means a limit.

`mail_status` answers for any owner credential. It names no recipient. It answers with:

- the transport, the sender and `sending`;
- the preflight, `checking`, `ready` or `refused`, with its reason and time;
- the queue depth and the count per state;
- the same counts for notices, under `queue.notices`;
- the last failure as `{ kind, at, purpose }`, with `purpose` `verification`, `recovery`, `invitation` or `notify`;
- the limits.

`refresh: true` runs the preflight again. `/_konae/health` carries `mail` with `transport`, `sending`, `preflight`, `depth` and `lastFailure`.

A job is `pending`, `accepted` (the provider took it), `delivered` (the provider reported delivery to the recipient's server) or `failed`.

No job state activates an account.

A failure kind is one of `provider-unavailable` (retrying, or out of retries), `rejected` (the provider refused that message), `sender-refused` (the provider refused the sender; sending stops until a preflight passes), `superseded` (a newer link replaced it, or its challenge ended), `link-expired`, `secret-unavailable` (the sealing secret changed), `bounced`, `provider-failed`, `suppressed`, `restored` (a restore ended it), and for a notice `sender-not-ready` (the preflight was not ready when the mutation ran, so the notice was recorded and never sent) and `notice-expired` (not sent within a day).

## Roles inside an app

The Kernel keeps no role for an app user. An app keeps roles in its own table and checks them in SQL against the actor's ID.

```json
{
  "kind": "mutation",
  "access": "authenticated",
  "statement": "UPDATE profiles SET role = 'admin' WHERE user_id = ?1 AND (SELECT role FROM profiles WHERE user_id = ?2) = 'admin'",
  "bindings": [{ "source": "input", "key": "userId", "type": "string", "maxLength": 64 }, { "source": "actor", "field": "id" }],
  "guard": "Only an admin of this app can make another admin."
}
```

The owner names the first administrator with `database_execute` operation `sql`, or in the editor's Data panel. Use the ID `app_users_list` returns.

`auth_session` answers `role: "member"` for every signed-in account and `role: "anonymous"` for a visitor, which tells signed in from signed out and nothing more.

## Read next

- [Invite people](../guides/invite-people.md)
- [Add a second owner](../guides/add-a-second-owner.md)
- [Accounts and access](../accounts-and-access.md)
- [Operate an installation](../operate.md#verified-accounts)

# Public and private apps can use passkeys

We accepted this decision on 2026-12-15 and extended it to existing accounts on 2026-12-16. The Kernel, editor and CLI implement this decision. [Browser and transfer tests](../../tests/passkeys.integration.test.ts) exercise virtual authenticators, local and S3 copies, and standalone recovery. A physical-device check remains before release. See the [implementation plan in Spanish](../plans/passkeys-para-apps-privadas.md).

Someone who builds a private app for personal use should be able to open it without configuring Google, running a mail service or writing a sign-in page. The app still needs an account to own rows and files when it moves to another machine.

## Decision

### The app chooses how its users sign in

The app controls which methods it offers. Each account owns its credentials. For a public or private app with Auth on and an isolated hostname, allow `["passkey"]`, `["password","passkey"]` and `["password","google","passkey"]`. Preserve email and Google sign-in and the existing signup policy when adding passkeys. Only the exclusive mode requires closed signup. Keep the top-level `signInMethods` field in `konae.json` as [ADR-0015](0015-an-app-turns-on-the-modules-it-uses.md) specifies.

An owner can add a passkey without migrating existing accounts. Refuse removing password sign-in while accounts or invitations exist. Refuse removing passkeys while a user has no email, a key remains active or a registration link is live. A user without email never gains password recovery or impersonation by joining a mixed app. Owner sign-in to Konae stays unchanged.

### The owner authorizes enrollment and the user creates the passkey

Use a single App accounts list with Create user and a Manage dialog per row. An optional email uses the invitation flow and preserves email verification. For an active account the owner can issue an addition link. The Kernel checks a live session for that same ID at both the start and end of registration. It rejects impersonation sessions. A new addition link cancels the previous one without ending normal sessions.

For a new user without email:

1. In Access > Users the owner chooses a display name and starts enrollment. The Kernel reserves a pending app account and issues a short-lived, single-use enrollment link for that account and app origin. Opening the link alone grants no session.
2. The link opens a Kernel page on the app's own host. The person confirms creation with their authenticator. The Kernel verifies registration, consumes the authorization and activates the account in one transaction. Cancellation leaves the owner free to restart enrollment for the same ID.
3. A private app prompts signed-out visitors before serving a page. A public app serves its pages to everyone and can link to `/_konae/login` for sign-in. A verified assertion issues the usual app session. The user returns to the requested private page or to the app root after explicit sign-in.

An email account uses its existing UUID as the WebAuthn user handle. A user without email has a stable ID, a separate opaque WebAuthn handle and a display name. Multiple credentials can belong to it. An account created this way has no email, no usable password and no email verification timestamp. This narrows [ADR-0003](0003-an-account-proves-its-email-before-it-holds-a-session.md) to accounts that use email for verification. Switching verification modes must leave passkey accounts alone. [Account notices](0012-email-leaves-through-one-queue-to-addresses-the-app-has-proved.md) skip recipients without verified addresses.

Server Actions still authorize the Runtime Actor by `actor.id`. A name grants no permissions. The owner's Konae session cannot open the app. Disable "Open as" and `kernel enter` for accounts without email so they cannot bypass the passkey requirement.

### Each app has its own WebAuthn scope

Use the exact hostname of the app's selected HTTPS address as the relying party ID. Verify the full origin against the Deployment's trusted address. Never accept the installation's parent domain, a shared path address, an unverified alias or an editor preview. Direct visitors on another address to the selected host before starting sign-in. [ADR-0014](0014-an-app-answers-on-its-hostname-a-custom-domain-or-a-path.md) explains the shared origin.

Use a maintained server library for [WebAuthn registration and authentication](https://www.w3.org/TR/webauthn-3/#sctn-rp-operations). Require discoverable credentials and user verification. Bind each fresh challenge to its purpose, app, origin and browser transaction. Bind registration to the authorized account. Before issuing a session, check the signature, credential ID and returned user handle against one active account in this app. Recheck policy, account state and revocation when consuming the challenge. One successful response consumes it once.

### Loss and recovery

Users can add a second passkey after proving possession of an existing one. Access > Users lists credentials and lets the owner revoke one. Revocation ends the account's sessions and outstanding authorizations. Warn before removing the last usable credential, but allow immediate revocation after loss.

If all credentials are lost, the owner can explicitly reset access for an account without email. Accounts with email keep their existing recovery methods. Require fresh owner authentication, identify the account by ID, record the operation, revoke old credentials and sessions, and issue a new enrollment link. Recovery preserves the ID and rows. It cannot resume a suspended account. A standalone Kernel needs an equivalent local administrative operation.

This gives the owner the power to take over a personal account through a visible reset. Limit that power to accounts created under this policy. Delegated credentials, including those with `manage_users`, cannot obtain enrollment or recovery links. Never put a link or challenge in audit logs.

### Moving the app

The app's `data/identity.sqlite` keeps user handles, credential IDs, public keys, relying party IDs and revocations. Private keys stay with the authenticator or passkey provider. Export strips sessions, links and pending challenges as in [ADR-0001](0001-an-app-is-one-folder-that-the-kernel-serves-with-or-without-konae.md#export-and-import). Restore must also respect revocations recorded after the backup.

On another machine the same passkey can work after the app regains the same verified hostname. A [different relying party ID](https://developer.mozilla.org/en-US/docs/Web/API/PublicKeyCredentialCreationOptions#rp) requires enrollment there. Warn before changing the host. Keep the app locked and offer recovery if no credential matches. Never rewrite a credential's relying party ID or silently enable a password.

## Rejected options

- Using the owner's editor cookie to open the app would make access depend on Konae and leave the standalone Kernel without an app identity.
- Issuing a passkey on the server would remove the user's authenticator from registration. An enrollment link can authorize creation without carrying a private key.
- Inventing an email address would make an account appear eligible for mail, password recovery or account matching.
- Sharing one relying party ID across apps would present credentials outside the app where the person enrolled.

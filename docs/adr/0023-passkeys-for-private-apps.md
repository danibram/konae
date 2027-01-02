# Public and private apps can use passkeys

Status: accepted.

We accepted this decision on 2026-12-15 for private apps. We extended it to existing accounts on 2026-12-16, to public apps on 2026-12-22 and to [open signup](#an-open-app-can-let-people-enroll-themselves) on 2026-12-23. It covers every app with accounts. The file name still says private apps, so that links to this record keep working. The Kernel, editor and CLI implement this decision. [Browser and transfer tests](../../tests/passkeys.integration.test.ts) exercise virtual authenticators, local and S3 copies, and standalone recovery. A physical-device check remains before release. See the [implementation plan in Spanish](../plans/passkeys-para-apps-privadas.md).

Someone who builds an app for personal use should be able to open it without configuring Google, running a mail service or writing a sign-in page. The app still needs an account to own rows and files when it moves to another machine.

## Decision

### The app chooses how its users sign in

The app controls which methods it offers. Each account owns its credentials. For a public or private app with Auth on and an isolated hostname, allow `["passkey"]`, `["password","passkey"]` and `["password","google","passkey"]`. Preserve email and Google sign-in and the existing signup policy when adding passkeys. The exclusive mode requires invitation signup, or open signup where [people enroll themselves](#an-open-app-can-let-people-enroll-themselves). Keep the top-level `signInMethods` field in `konae.json` as [ADR-0015](0015-an-app-turns-on-the-modules-it-uses.md) specifies.

An owner can add a passkey without migrating existing accounts. Refuse removing password sign-in while any account or unexpired pending invitation exists. Refuse removing passkeys while a user has no email, a key remains active or a registration link is live. A user without email never gains password recovery or impersonation by joining a mixed app. Owner sign-in to Konae stays unchanged.

### The owner authorizes enrollment and the user creates the passkey

Use one App accounts list with a **Passkeys** control per row. **Create user** offers direct enrollment with a name and optional email, even without a mail service. A separate email invitation proves access to the mailbox on acceptance and offers the methods the app allows.

An active account may still lack its first credential after the owner approves it. The Kernel decides whether the owner can start first enrollment, add another key or recover access. First enrollment requires an account with no prior passkey, password or email proof. The owner can replace a pending invitation or initial password setup for that account. The Kernel cancels the competing links and keeps the account ID. An owner approval does not prove access to the email address.

To add a key to an account with access, the Kernel checks a live session for that same ID at both the start and end of registration. It rejects impersonation sessions. A new addition link cancels the previous one without ending normal sessions.

For a first registration:

1. In **Settings > Access > Users** the owner starts enrollment. The Kernel reserves a pending app account and issues a single-use link for that account and app origin. It lasts seven days. A link that adds or replaces a key on an account in use lasts ten minutes. Opening the link alone grants no session.
2. The link opens a Kernel page on the app's own host. The person confirms creation with their authenticator. The Kernel verifies registration, consumes the authorization and activates the account in one transaction. Cancellation leaves the owner free to restart enrollment for the same ID.
3. A private app prompts signed-out visitors before serving a page. A public app serves its pages to everyone and can link to `/_konae/login` for sign-in. A verified assertion issues the usual app session. The person returns to the page they asked for, under the [return rule of ADR-0026](0026-apps-may-draw-their-own-access-screens.md#one-rule-for-the-return-address). Until 2026-12-23 an explicit sign-in always opened the front page. A public app can also draw that sign-in page itself.

An email account uses its existing UUID as the WebAuthn user handle. A user without email has a stable ID, a separate opaque WebAuthn handle and a display name. Multiple credentials can belong to it. An account created this way has no email, no usable password and no email verification timestamp. This narrows [ADR-0003](0003-an-account-proves-its-email-before-it-holds-a-session.md) to accounts that use email for verification. Switching verification modes must leave passkey accounts alone. [Account notices](0012-email-leaves-through-one-queue-to-addresses-the-app-has-proved.md) skip recipients without verified addresses.

Server Actions still authorize the Runtime Actor by `actor.id`. A name grants no permissions. The owner's Konae session cannot open the app. Disable "Open as" and `kernel enter` for accounts without email and for all accounts in passkeys-only apps.

### An open app can let people enroll themselves

We added this on 2026-12-23. An owner who wants anyone to join should not have to issue each link by hand. `signupPolicy.passkeys` lets a visitor create an account without email. It is off by default, so an upgrade changes no published app. It requires signup mode `open` and passkeys among the sign-in methods. Invitation and allowlist modes depend on an email, so they refuse it.

The Kernel chooses the account ID and WebAuthn handle and keeps them in the challenge with the name the visitor typed. It creates the account, its credential and its session in one transaction when the authenticator answers, so an abandoned attempt leaves no account. It checks the policy again at that moment. These accounts follow the same rules as the ones an owner enrolls.

Nothing proves who the visitor is, so one person can create several accounts. The Kernel limits attempts per client address and refuses new accounts of this kind once the identity database is half full, which leaves room for sign-ins. No operation deletes an app account yet, so an app that reaches that point stays there.

### Each app has its own WebAuthn scope

Use the exact hostname of the app's selected HTTPS address as the relying party ID. Verify the full origin against the Deployment's trusted address. Never accept the installation's parent domain, a shared path address, an unverified alias or an editor preview. Direct visitors on another address to the selected host before starting sign-in. [ADR-0014](0014-an-app-answers-on-its-hostname-a-custom-domain-or-a-path.md) explains the shared origin.

Use a maintained server library for [WebAuthn registration and authentication](https://www.w3.org/TR/webauthn-3/#sctn-rp-operations). Require discoverable credentials and user verification. Bind each fresh challenge to its purpose, app, origin and browser transaction. Bind registration to the authorized account. Before issuing a session, check the signature, credential ID and returned user handle against one active account in this app. Recheck policy, account state and revocation when consuming the challenge. One successful response consumes it once.

The browser, challenge and transaction cookie use a five-minute timeout. Request `residentKey: "required"` and `requireResidentKey: true` on every registration. The [WebAuthn credential properties extension](https://www.w3.org/TR/webauthn-3/#sctn-authenticator-credential-properties-extension) makes the unsigned `rk` report optional. Reject an explicit `false`. When the report is absent, rely on the browser to enforce the request and verify the registration as usual. A provider that ignores the requirement could leave someone unable to sign back in. Test registration and a fresh sign-in on the same device.

### Loss and recovery

Users can add a second passkey after proving possession of an existing one. Access > Users lists credentials and lets the owner revoke one. Revocation ends the account's sessions and outstanding authorizations. Warn before removing the last usable credential, but allow immediate revocation after loss.

The [editor](../../src/components/AccountPasskeyDialog.tsx) shows owner recovery when the [Kernel](../../kernel-rs/kernel/src/app_accounts/passkeys.rs) reports `canResetPasskeys`. This includes accounts without email, owner-approved accounts that rely on passkeys, and accounts that accepted an invitation with a passkey and have no password. In passkeys-only apps, this includes older records without a password marker. A suspended account cannot reset. Accounts with a password use email recovery.

The editor warns that anyone holding the new link can take over the account. The owner must confirm the account ID in their [own session](../../kernel-rs/konae/src/mcp/mod.rs). The Kernel also requires the owner's password or a Clerk sign-in within the last five minutes. Delegated credentials cannot issue enrollment or recovery links, even with `manage_users`. The Kernel audits the operation, revokes old keys, ends sessions and replaces earlier links. Keep tokens and challenges out of logs. The standalone Kernel exposes [local passkey commands](../cli.md).

A reset sets the account to `pending` and preserves `verified_at`. The editor reads `canResetPasskeys` and `canEnrollPasskey` from `app_users_list` to distinguish a lost reset link from an invitation that nobody accepted. It checks the account ID, pending state and `enrollmentId` before showing the link. The link allows one registration within ten minutes. Registration reactivates the same ID and preserves access to its rows and files.

### Moving the app

The app's `data/identity.sqlite` keeps user handles, credential IDs, public keys, relying party IDs and revocations. Private keys stay with the authenticator or passkey provider. Export strips sessions, links and pending challenges as in [ADR-0001](0001-an-app-is-one-folder-that-the-kernel-serves-with-or-without-konae.md#export-and-import). Restore must also respect revocations recorded after the backup.

On another machine the same passkey can work after the app regains the same verified hostname. A [different relying party ID](https://developer.mozilla.org/en-US/docs/Web/API/PublicKeyCredentialCreationOptions#rp) requires enrollment there. Warn before changing the host. Keep the app locked and offer recovery if no credential matches. Never rewrite a credential's relying party ID or silently enable a password.

## Rejected options

- Using the owner's editor cookie to open the app would make access depend on Konae and leave the standalone Kernel without an app identity.
- Issuing a passkey on the server would remove the user's authenticator from registration. An enrollment link can authorize creation without carrying a private key.
- Inventing an email address would make an account appear eligible for mail, password recovery or account matching.
- Sharing one relying party ID across apps would present credentials outside the app where the person enrolled.

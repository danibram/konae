# Owners and app users share account rules in separate scopes

Status: accepted.

[ADR-0023](0023-passkeys-for-private-apps.md) defines an exception for accounts without email in public and private apps. Those accounts prove control of a credential without claiming an email address.

An email typed into a form proves nothing about who controls it. Konae and each app need the same verification, recovery and suspension rules. An app must also keep working when it moves to an installation with different sign-in providers.

## Decision

The account core in `kernel-rs/kernel/src/app_accounts/auth.rs` scopes owners to the installation's `konae.sqlite` and app users to each app's `data/identity.sqlite`. Only active accounts get sessions. Session checks include account state, as do delegated owner tokens. Suspension therefore takes effect without a sweep.

### Proof and recovery

`KONAE_ACCOUNT_VERIFICATION=required` accepts only an email at signup. The recipient chooses the password on verification, so somebody else cannot preselect it. A challenge binds a purpose and scope to an expiring hash. Opening a link changes nothing. One transaction consumes the proof and completes the account change, so concurrent answers cannot redeem the same link twice. A link can open on another device.

Password sign-in verifies the hash outside the write lock and checks the credential and active state again when issuing a session. The oldest session expires when an account exceeds 20. A signup hint depends on a cookie set for every request, so it cannot reveal account existence.

The default `local` mode permits unverified signup for development without mail. Switching to `required` moves unverified accounts to pending unless the app owner has approved them and revokes their sessions once per switch. Without a working [mail sender](0012-email-leaves-through-one-queue-to-addresses-the-app-has-proved.md), signup and recovery in required mode return 503. Active users can still sign in.

### Session lifetime

An app session ends after seven days without use. We changed this on 2026-12-23, because a session used to end seven days after sign-in and signed out people who opened the app every day. The Kernel writes the new end in the background, at most once a day, so opening a page does not wait for that write. A session that has ended cannot come back. The Kernel's record decides the end, and the cookie lives longer than the record.

An owner's "Open as" session never renews, because it acts as somebody else. Owner sessions in the editor keep a fixed end, seven days after sign-in and one hour with Clerk.

### Admission

On 2026-12-23 we merged Closed into Invitation only. Both refused self-signup and accepted an invitation, so the owner had to choose between two names for one rule. The Kernel reads `closed` as `invitation`.

On the same day Invitation only became the policy of every new app. Public apps used to start with Open, so a public app with accounts let strangers join before its owner had chosen that. Published apps keep their policy. A published app or an imported package that names no policy also keeps the old default, which is Open when it is public and Invitation only when it is private.

The Kernel checks Signup Policy in the account transaction. New apps start with Invitation only, which requires an invitation and blocks self-signup and its pending verifications. Owners can also invite under Open. An Allowlist requires a matching address or domain even for invitations.

An invitation creates a pending account. It cannot reactivate a suspended account or replace an active account. Leaving Open keeps outstanding invitations valid until expiry or revocation. An invitation activates the account with any method the app offers, because the link already proves the address. After export a pending invitation needs a new link. Managing app users, invitations and signup requires `manage_users`.

Konae admits owners separately. The setup key works only before the first owner or invitation code exists. An operator can issue a single-use hashed code. Creating the owner consumes the code in the same transaction. A taken email also consumes a valid code. Without a valid code the response reveals no account state. The code grants admission and the account still follows the verification policy. See [Owner signup](../reference/accounts.md#owner-signup).

### Google sign-in

Each app uses its own Google client so its owner controls the consent screen and registered hosts. The Kernel requires both `google_client_id` and `google_client_secret` with use `google` before enabling sign-in and prevents their deletion while enabled. It accepts only the app's registered callback addresses. The home address offers no Google sign-in.

The Kernel uses Google's fixed key endpoint and verifies issuer, audience, expiry, nonce and email proof. It links accounts by case-insensitive email when Google controls the address through Gmail or the matching `hd` claim. A verified third-party address alone could reflect past access. Linking by provider subject would tie accounts to one client.

Signup Policy still applies to new accounts. First proof invalidates an unverified password and previous sessions. Password recovery lets the recipient choose a password.

## Consequences

The app carries its sign-in methods but leaves the Google client behind. Password sign-in remains available while the destination owner configures the client and callbacks. See [Accounts and sign-in](../reference/accounts.md) for the routes and invitation states.

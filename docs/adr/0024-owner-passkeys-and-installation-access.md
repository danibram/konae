# Owner passkeys and installation access

Implemented on 2026-12-17. See the [operator guide](../operate.md#owner-passkeys-and-installation-counts) and [verification plan](../plans/owner-passkeys-and-installation-access.md).

An owner wants to sign in on a new browser and find the same projects. Someone running Konae wants to know how many projects and databases the installation holds. The second task needs totals across owners.

## Owner sign-in

Offer passkeys alongside passwords for existing native Konae accounts. Keep [owner admission and email verification](0003-an-account-proves-its-email-before-it-holds-a-session.md) intact. A passkey signs the person into the same owner ID. It cannot create an owner or prove an email address.

Check the editor's exact origin at registration and sign-in. Use its hostname as the WebAuthn relying party ID. Keep owner credentials in the installation's `konae.sqlite`. The [private app passkey proposal](0023-passkeys-for-private-apps.md) has its own enrollment flow. App accounts, challenges, credentials and sessions stay separate.

Leave [Clerk installations](../clerk-owner-access.md) on Clerk. The first release covers native accounts. A later proposal can cover verified access for Clerk owners without enabling a second way around Clerk admission.

## A read-only installation role

The first native owner gets the **Installation viewer** role on their first passkey. Record their ID in the admission transaction, even if email verification is pending. Only an active owner can enroll. A faster enrollment by another owner never changes that choice.

On upgrade, select the earliest account by creation time and insertion order. Apply the default to its oldest key if the owner is active, has no grant and the audit log records no revocation for that key. Record the decision separately from the key so removal, suspension or recovery cannot repeat it. The [operator](../../CONTEXT.md#words-for-running-an-installation) can approve more keys or revoke any grant.

| Who | What they can do |
| --- | --- |
| App user | Open an app and use the rows and files its rules allow. |
| Owner | Work on their own projects and manage their own sign-in methods. |
| Owner with an installation grant | Verify the approved passkey to count owners, projects, Deployments and main app databases. |
| Operator with server access | Grant and revoke the role locally. Keep existing account and recovery commands. |

Keep the ordinary project list and all ownership checks unchanged. The Installation panel in Owner account returns four numbers. It provides no owner directory, project list, access to other workspaces or app data. It cannot publish, export, change ownership or use "Open as".

Each grant belongs to one passkey. Opening Installation requires a fresh proof with that key. A password reset or a newly added passkey alone cannot recover this privilege. The operator can authorize a replacement from the server even when nobody can open the view.

Konae checks the grant on every request. Each proof permits one read. The page clears the result after ten minutes. An OAuth token, agent credential or app session cannot exercise the role. The standalone Kernel, app manifest and app folder stay unchanged. An [app export](0001-an-app-is-one-folder-that-the-kernel-serves-with-or-without-konae.md#export-and-import) carries neither owner passkeys nor installation grants.

## Why limit the first release to reads?

Installation totals need no access to app rows. Suspending an owner also revokes credentials and must survive recovery. Keep suspension and invitation codes in the operator CLI until a separate decision covers permissions, confirmation and failure recovery for each write.

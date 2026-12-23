# Invite people

Set the Deployment's Signup Policy, then send an invitation to each email that should get an app account.

## Before you start

- **A published app.** Settings > Access > Users invites people and lists accounts only once the app has a Deployment.
- **An installation that can send email.** Settings > Access > Users says so at the top when it cannot. A local installation sends no email and shows each link once, with a **Copy** button, so you can send it yourself. Over MCP, call `mail_status` and look for `sending: true`. Without a mail transport, `app_invitations_create` refuses and creates nothing. From an app folder, run `bun run konae -- tool mail_status --dir <folder>`.

## Steps

1. **Open Settings > Access > Users.** Open the project and go to Settings > Access > Users. After a deploy with the Invitation only policy, the deploy dialog also offers **Invite people**. After a deploy of a private app with no app account, it offers **Invite yourself** first, which invites the owner's email.
2. **Check the Signup Policy.** It is in Settings > Access > Sign-in, under **Who can create an app account**. Change it if the app needs another one. Existing accounts keep working.
3. **Send the invitations.** Under **Invite people**, at the top, enter the email addresses and send. Invite only the people the owner asked for, because this sends email.
4. **The person accepts.** They open the link and choose a password, and the page signs them in.

To give the account a display name, or to add a person without an email, choose **Create user** under **App accounts**. With an email, the person gets an invitation. Without one, you get a link that registers a passkey, and it turns passkeys on for the app.

Resend or revoke an invitation from the list of invitations below **Invite people**. Under **App accounts** you can also suspend and resume an account. Suspension ends its sessions and keeps its rows. To delete an account without email that nobody has used yet, choose **Passkeys** beside it and then **Remove account**. A person who was suspended before accepting an invitation needs a new one.

## Check it worked

- In Settings > Access > Users, the accepted account shows under **App accounts**.
- After `module_set`, read the policy back with `modules_read` under `modules.auth.state.signupPolicy`.
- After `app_invitations_create`, `app_invitation_resend` or `app_invitation_revoke`, read each invitation's state with `app_invitations_list`.
- After `app_user_suspend` or `app_user_resume`, read the account back with `app_users_list`.

An export carries each invitation as history without its link, so the owner resends it after an import.

## How it works

The Signup Policy decides who may create an app account. It is one of four:

- Open, anyone
- Invitation only, only through an invitation
- Closed, nobody signs up, though an invitation the owner sends can still be accepted
- Allowlist, exact emails or `@domain` entries, an advanced option

A public Deployment starts Open. A private one starts Closed when its first release names no policy. The editor's deploy dialog preselects Invitation only for a private app, and `konae init` writes `invitation`, so a first release from either door names it. A later publish keeps the policy, except that it turns Open into Closed when it makes the app private.

An invitation is the owner's offer of an account in one app to one email, sent as a link that works for seven days. Accepting it sets the password and activates the account.

## Over MCP

1. **Log in with the `manage_users` permission.** Every `app_` tool needs it, and `modules_read` reads the Signup Policy with `read`.

    ```sh
    KONAE_EMAIL=you@example.com KONAE_PASSWORD=... \
    bun run konae -- login --dir <folder> --url http://localhost:4173 --manage-users
    ```

    To sign in through the browser without putting the password in the shell, run `login --browser` with the same flags instead. The token lands in `<folder>/.konae/credentials.json` for an MCP client to use. Decide what it may call from `session_inspect`'s `can` map. A tool the credential lacks names the permission it needs.
2. **Set the policy if the app needs another one.** Call `module_set` on `auth` with a `signupPolicy` option whose `mode` is `open`, `invitation`, `closed` or `allowlist`. Keep allowlist entries as an array. The Deployment's ID is the `id` in `konae.json`.

    ```sh
    bun run konae -- tool modules_read '{"projectId":"<id>"}' --dir <folder>
    bun run konae -- tool module_set '{"projectId":"<id>","module":"auth","options":{"signupPolicy":{"mode":"invitation","allowlist":[]}}}' --dir <folder>
    ```

3. **Send the invitations.** Call `app_invitations_create` with `projectId`, `emails` and an `idempotencyKey`. It emails each address a link to `/_konae/invitation#invitation=<token>` on the app's host. Call it only when the owner asked for those invitations.

    ```sh
    bun run konae -- tool app_invitations_create '{"projectId":"<id>","emails":["ana@example.com"],"idempotencyKey":"invite-ana-1"}' --dir <folder>
    ```

4. **The person accepts.** They open the link and choose a password, and the page signs them in.
5. **Resend or revoke if needed.** `app_invitation_resend` sends a new link that replaces the earlier one. `app_invitation_revoke` ends an invitation and removes the pending account it created, if nobody used it.

On the development transport, which sends no email, `app_invitations_create` and `app_invitation_resend` answer `delivery: "local-mailbox"` and the link as `acceptUrl`, once, for the owner to hand over.

Apps created with `konae init` open in the editor with the same sources as folder-created apps. The project card loads metadata, and opening it loads the app files. [MCP tools and guide topics](../mcp-tools.md) lists every `app_` tool.

## Where the email lands while you try it

- On `bun run dev:local`, every account and invitation email lands in `data/kernel-local/mailbox.jsonl` and goes to no provider.
- On `bun run konae -- dev --dir <folder>`, it lands in `<folder>/.konae/kernel/mail-testbox.jsonl`. When the policy is not Open and the app holds no account yet, `dev` invites `test@example.com` and prints `Test account: open <link> and choose a password.` To invite another address, run the `kernel invite <email> --app <id>` command that `dev` prints. `bun run konae -- events --dir <folder>` lists each email with its link.

The editor preview sends no email, so try invitations on one of these or on a Deployment.

## Your own app account

Your owner account does not sign you in to the app. For an app without email, [create your own app account and invite people by QR code](../accounts-and-access.md#passkeys-only). For an email account, sign up, or accept an invitation, with your email like anyone else. When the app keeps roles in its own table, give yourself one with SQL. The `members` template's first owner is this statement, with your account ID from Settings > Access > Users or `app_users_list`:

```sql
UPDATE profiles SET role = 'owner' WHERE user_id = '<account id>';
```

Run it in the editor's Data panel, or with `bun run konae -- sql --dir <folder> --prod "<statement>"` for an app published with the CLI.

## Read next

- [Add a second owner](./add-a-second-owner.md)
- [Take the app elsewhere](./take-the-app-elsewhere.md)
- [Refuse a write with guard](./refuse-a-write-with-guard.md)
- [Accounts and access](../accounts-and-access.md)
- [Accounts and sign-in](../reference/accounts.md)

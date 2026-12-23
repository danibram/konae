# Give the app an address

Every Deployment answers on a hostname Konae generated. You can move that name, add a custom domain, or turn on a short path on the installation's domain.

## The three addresses

| Address | Looks like | Needs |
| --- | --- | --- |
| Generated hostname | `notes.example.com` (or `notes-1a2b3c.example.com` if that slug is taken) | Nothing. Every Deployment has one, and republishing keeps it. `hostname_set` moves it to another free name. |
| Custom domain | `notes.example.org` | DNS you control, and a proxy that terminates TLS for the name. |
| Path address | `example.com/p/notes` | An installation with `KONAE_DOMAIN` set. No DNS of your own. |

The generated hostname keeps answering when you add either of the others. Add a custom domain when you control the DNS for a name. Turn on a path address when you do not, and the app has no private data.

## In the editor

Open **Settings > Addresses** on a published app.

- Under **Address**, type another name, choose **Change address** and confirm with **Move address**.
- Under **Your own domain**, enter the hostname and choose **Add domain**. Add the TXT record it shows at your DNS provider, then choose **Check TXT record**.
- Under **Path address**, turn the path on and give it a name. This part needs an installation with `KONAE_DOMAIN` set.

The sections below do the same from an app folder or over MCP, and explain each effect.

## Before you start

- **A login.** The commands run from an app folder whose `.konae/credentials.json` holds your login, or with `KONAE_MCP_TOKEN` set.
- **The project ID.** `hostname` and `domain` take it from the folder's `konae.json`. `tool path_set` takes it as `projectId`.

## Move the generated hostname

1. **Check the current name.** `bun run konae -- hostname --dir ./my-app` prints it.
2. **Register the new Google callback, if the app offers Google sign-in.** Add `https://<name>.<suffix>/_konae/auth/google/callback` to the app's Google client. The answer to the next step names it as `googleCallback`.
3. **Move it.** Pass one label, such as `notes`. Over MCP the same step is `hostname_set` with the `projectId` and the new `name`.

    ```sh
    bun run konae -- hostname --dir ./my-app --set notes
    ```

4. **Give the new address to services.** A service that calls the app's HTTP routes may not follow the redirect, so give it the new address.

The app answers on `notes.<suffix>` at once. Its old name redirects there, so links already sent keep working. App users sign in again on the new name. A name another app holds, or held before, is refused. For a hostname outside the installation's suffix, add a custom domain instead.

## Add a custom domain

1. **Point the name at the proxy.** Add a CNAME or an A record for the hostname that points at the installation's proxy. The Kernel issues no certificate, so the proxy terminates TLS for the name.
2. **Ask for the proof record.** Over MCP the same step is `domain_set`.

    ```sh
    bun run konae -- domain --dir ./my-app --set notes.example.org
    ```

    The command prints a TXT record named `_konae.notes.example.org`.
3. **Add the TXT record and run the command again.** Add the record at your DNS provider, then run the same command. The Kernel looks the record up itself, and the answer changes from `pending` to `active`.

## Turn on a path address

1. **Turn it on.** Call `path_set` with `enabled: true` and, if you want one, a `name` of 3 to 40 letters, digits and hyphens. An app with accounts also needs `acceptSharedOrigin: true`, as [Shared origin](#shared-origin) explains.

    ```sh
    bun run konae -- tool path_set '{"projectId":"<id>","enabled":true,"name":"notes"}' --dir ./my-app
    ```

    The app then answers at `<domain>/p/<id>` and at `<domain>/p/<name>`.
2. **Read it back.** `path_read` lists the addresses.

To try a path address locally, use the Compose stack. It sets `KONAE_DOMAIN=localhost`, so paths answer at `http://localhost:8080/p/<name>`.

## Check it worked

- `domain_read` shows the custom domain's `status`, `pending` or `active`. `path_read` shows `enabled` and the `addresses`.
- `project_inspect` shows the Deployment's `url` after a move.
- Open each address and call one Server Action from the page.

## The generated hostname

Konae names every app under the installation's app suffix, `KONAE_HOST_SUFFIX`. The first publish takes `<slug>.<suffix>` when no other app holds it, and `<slug>-<code>.<suffix>` otherwise, with a code from the app's ID. Every later release keeps that name.

Before the first release, `release_plan` answers the name as `hostname` and `url`, with `firstRelease: true`, and `konae publish` prints it. Read it before you register Google sign-in or share links.

A name under the suffix is never a custom domain. `domain_set`, and `konae domain --set`, refuse it with:

```
notes.apps.example.com is under this installation's app suffix apps.example.com, where Konae names apps itself. Move the app's generated hostname there with hostname_set, or name a hostname outside the suffix.
```

The name belongs to the installation, and the app folder does not carry it. An export leaves it behind. An import on another installation gets a name under that installation's suffix by the same rule.

## Choose the passkey address

If passkeys are on, verifying a new custom domain keeps sign-in on the generated hostname. Check the custom address over HTTPS first. Under **Settings > Addresses**, choose **Use custom domain for passkeys** and confirm the move. With MCP, call `domain_set` again with the verified `hostname` and `passkeyHost: "custom"`. Read `domain_read` and check `passkeyOrigin`.

Passkeys work only on the hostname where people registered them. [Plan how people will sign in](../reference/export-and-import.md#moving-passkeys) before switching. Select the generated address again before removing or replacing the domain.

## Custom domain details

`--deployment <id>` names another Deployment than the folder's. The Deployment's ID is the `id` in `konae.json`, and `project_inspect` shows it too.

On the custom domain the app has its own origin. A session made there stays there, and one made on the generated hostname stays on the generated hostname. Email links use the custom domain once it serves. `--clear`, or `domain_clear`, removes it.

## Shared origin

A path address needs `KONAE_DOMAIN`. The app whose path holds the name `konae-home` also answers `<domain>/`.

Every path and the installation's home share one origin. Any other app on that domain, including other owners' apps, can use the sessions of this app's users. An app with accounts therefore needs `acceptSharedOrigin: true` before its path turns on. Without it the call refuses with `path.shared-origin`.

An app has accounts when it is private, when its accounts are on, when it declares `fileAccess: "app-users"`, or when one of its actions has an access other than `anonymous`. For an app with private data, prefer its own hostname. An app that calls the SDK has its accounts on, so most public apps need the acceptance too. [Path address](../reference/addresses.md#path-address) gives the exception.

Write the app's links and file references as relative paths, such as `about.html` and not `/about.html`. A root-relative URL leaves the `/p/<name>` prefix, and the build warns about each one.

## Read next

- [The reference on custom domains](../reference/addresses.md#custom-domain) and [on path addresses](../reference/addresses.md#path-address), with every refusal
- [Accounts and access](../accounts-and-access.md)
- [Take the app elsewhere](./take-the-app-elsewhere.md)

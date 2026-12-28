# Owner MCP walkthrough: operate an app

This walkthrough follows an outside agent that operates one app through the owner's MCP, from its first credential to an import on a second installation.

The agent gets an Agent Credential and creates a project. It runs the project on this machine and gives it a second page, a signed webhook, an API key, a guarded mutation, a Signal and a private file. Then it invites an app user, checks the app against its Action Contract and reads its Usage and Signals. Last, it exports the app and imports it on another installation. Publishing uses `konae publish`, the CLI release path. Every command and answer on this page comes from a recorded run.

The owner's MCP manages the app and is never for the app's users. An app user's agent reads rows through App MCP instead, as [Send things out of the app](what-konae-offers.md#send-things-out-of-the-app) shows.

## How to read this page

- The walkthrough uses ports 4173 and 4174 for the two installations and 8796 for local `dev`. The events page uses the next port.
- App addresses use `<slug>.localhost` on the installation or local `dev` port.
- The owner MCP is at `<installation URL>/mcp`. The owner MCP handles operations.
- An app's runtime MCP is at `/_konae/mcp` on its app host.
- `konae publish` uses the same release checks as the editor.

A tool call is shown as the `params` of a JSON-RPC `tools/call` request to `<Kernel URL>/mcp` with `Authorization: Bearer <token>`. Its answer follows in one of three shapes:

- The tool's `structuredContent`, as `{ "result": ... }`.
- A tool error, as `{ "refused": "<text>" }`.
- A JSON-RPC error, as `{ "error": "<message>"}`.

Some long answers show only the fields the step needs. Angle-bracket values mark changing data. [The reference](reference/README.md) explains every tool, and [the miniapp SDK](sdk.md) explains every call an app makes.

## 1. Get an Agent Credential with an invitation code

A new owner needs an invitation code from the installation's operator. The operator issues one on the server with the server binary `konae`, which is not the `bun run konae` CLI, and the `KONAE_DATA_DIR` of the running installation:

<!-- walkthrough:operator -->
```sh
konae owner-code-create --note 'Walkthrough agent'
```

```text
Invitation code, shown once: <invitation code>
ID: <code id>
Expires: <expiry>
It creates one owner account. The setup key no longer creates accounts on this installation.
```
<!-- /walkthrough:operator -->

`konae login` creates the account with that code and saves a 24-hour token in the folder. It always asks for `read`, `write` and `publish`. A delegated token cannot add a permission to itself later, so ask now for every permission the work needs. Add `--manage-users` to invite people and `--export-data` to export.

<!-- walkthrough:login -->
```sh
KONAE_EMAIL=agent@walkthrough.test KONAE_PASSWORD=walkthrough-agent-password KONAE_INVITATION_CODE=<invitation code> bun run konae -- login --dir /tmp/orders --url http://localhost:4173 --manage-users --export-data
```

```text
Saved a 24-hour MCP credential in .konae/credentials.json. Keep .konae out of Git.
```
<!-- /walkthrough:login -->

`session_inspect` shows what the token holds. Decide what the token may do from its `can` map. The token is in `/tmp/orders/.konae/credentials.json`, with the installation's address. `publish`, `pull`, `export --with-data`, and `sql` and `events` with `--prod` read it from there. `KONAE_MCP_TOKEN` overrides it.

<!-- walkthrough:session -->
```json
{
  "name": "session_inspect",
  "arguments": {}
}
```

```json
{
  "result": {
    "browserSession": false,
    "buildWorkerAvailable": false,
    "can": {
      "createTokens": false,
      "export_data": true,
      "manage_users": true,
      "projectBuild": true,
      "projectBuildCancel": true,
      "projectBuildRead": true,
      "projectBuildReview": true,
      "projectDependenciesEdit": true,
      "publish": true,
      "read": true,
      "write": true
    },
    "displayName": null,
    "managedBuilds": false,
    "ownerId": "<owner id>",
    "projectIds": [],
    "scopes": [
      "read",
      "write",
      "publish",
      "manage_users",
      "export_data"
    ]
  }
}
```
<!-- /walkthrough:session -->

## 2. Read what the platform says about itself

`platform_describe` lists the yardstick, first run, workflow and guide topics. `platform_guide` returns one topic. Start with `rules`, then `pieces`, then `credentials` for permissions.

<!-- walkthrough:describe -->
```json
{
  "name": "platform_describe",
  "arguments": {}
}
```

```json
{
  "result": {
    "anonymousRuntimeTools": [
      "auth_session",
      "actions_invoke",
      "files_list",
      "files_read",
      "transfer_read",
      "transfer_status",
      "transfer_cancel",
      "auth_signup",
      "auth_verify",
      "auth_recover",
      "auth_reset"
    ],
    "chunkBytes": 4194304,
    "credentialScope": "A project-scoped credential can act only on the existing project IDs it names, within its permissions. It cannot create projects.",
    "files": {
      "maxFileBytes": 2097152,
      "quotaBytes": 20971520
    },
    "firstRun": "Run konae init and konae dev, then konae login --browser and konae publish. Read the published configuration with project_inspect, open the Deployment URL, sign in if the app is private, and call a real Server Action through its runtime MCP endpoint with the appropriate app session.",
    "guideTopics": [
      "rules",
      "pieces",
      "design",
      "credentials",
      "development",
      "actions",
      "sdk",
      "publishing",
      "users",
      "portability",
      "refusals"
    ],
    "localDevelopment": "Use bun run konae -- init, dev, build, contract, login, publish, pull, sql, events, tool, conform or export; the development topic of platform_guide lists them. Development uses an isolated local Kernel. All platform operations use authenticated MCP. On a public app, actions declared anonymous run without a session, and visitors can list and read files uploaded as public. Uploads and private files require sign-in. Private apps require sign-in for everything.",
    "maxTransferBytes": 33554432,
    "name": "Konae",
    "protocolVersion": "2025-11-25",
    "runtimeEndpoint": "/_konae/mcp",
    "runtimeTools": [
      "auth_session",
      "auth_logout",
      "actions_invoke",
      "files_list",
      "files_read",
      "files_upload",
      "files_update",
      "files_delete",
      "ftps_upload_create",
      "ftps_upload_status",
      "transfer_read",
      "transfer_status",
      "transfer_cancel",
      "transfer_begin",
      "transfer_write",
      "transfer_complete",
      "auth_signup",
      "auth_verify",
      "auth_recover",
      "auth_reset"
    ],
    "workflow": [
      "konae init and konae dev",
      "konae login --browser",
      "konae publish",
      "project_inspect",
      "open the Deployment URL and sign in if the app is private",
      "call a real Server Action through the runtime MCP endpoint with the appropriate app session"
    ],
    "yardstick": "A person who does not write code, and a person who does, make the same small app and take it to another machine with its accounts, its data and its rules unchanged."
  }
}
```
<!-- /walkthrough:describe -->

<!-- walkthrough:guide -->
```json
{
  "name": "platform_guide",
  "arguments": {
    "topic": "credentials"
  }
}
```

```json
{
  "result": {
    "browser": "When nobody has the owner's password, run bun run konae -- login --browser --dir <folder> --url <installation URL>, with the same flags. It prints an address and opens it; hand the address to the owner, who opens it in a browser on the same machine, signs in and allows access within 5 minutes. It saves the same 24-hour token in the same file, one hour under Clerk. No password or token passes through the terminal or the agent.",
    "flags": {
      "--export-data": "adds export_data",
      "--manage-users": "adds manage_users"
    },
    "login": "bun run konae -- login --dir <folder> --url <installation URL> reads KONAE_EMAIL and KONAE_PASSWORD, and asks for either one that is unset when it runs in a terminal. Add KONAE_INVITATION_CODE, the code the operator issued with konae owner-code-create, to create the account, or KONAE_SETUP_KEY for an installation's first owner. It saves a 24-hour token with read, write and publish, and the installation's address, in <folder>/.konae/credentials.json, which publish, pull, push, secret, domain, hostname, tool, export --with-data, and sql and events with --prod read. KONAE_MCP_TOKEN overrides that file. On a Kernel that verifies email, creating the account sends a link; on a Kernel on the same machine, --verify-from <data folder>/mailbox.jsonl answers it with KONAE_PASSWORD in the same run.",
    "oauth": "An MCP client with OAuth reads /.well-known/oauth-authorization-server, registers at /oauth/register, and sends the owner to /oauth/authorize with PKCE S256, resource <origin>/mcp and a scope of read, write, publish and manage_users. A client that redirects to http://127.0.0.1, localhost or [::1] gets a 24-hour token and may also ask for export_data; any other client gets a one-hour token without export_data. Under Clerk every token lasts one hour. There is no refresh token.",
    "permissions": {
      "builds": "Starting or cancelling a build needs write or publish. Reading a build needs read, write or publish. Editing dependencies needs write. Each operation checks projectIds.",
      "export_data": "project_export and reading its downloads",
      "manage_users": "module_set for auth, app_users_list, app_user_suspend, app_user_resume, app_user_enter, app_user_verify and app_user_send_verification from the owner's browser session, app_invitations tools, ftps_credentials_list, ftps_device_create, ftps_device_rotate and ftps_credential_revoke",
      "module_set": "Changes a module whose registry permission is held by the credential",
      "modules_read": "Reads module state and options; requires read",
      "none": "platform_describe, platform_guide, session_inspect and mail_status",
      "ownerSession": "tokens_list, token_create, token_revoke, app_user_enter, app_user_verify and app_user_send_verification",
      "publish": "release_plan, release_apply, secret_set, secret_delete, api_keys_create, api_keys_revoke, hostname_set, domain_set, domain_clear, path_set, path_clear, maintenance_set, contact_email_set, module_set for modules with publish permission, project_import, and initialSignupPolicy on a first release",
      "read": "projects_list, project_inspect (including deployment.signupPolicy and optional includeAssets), project_sources_read, release_read, modules_read, domain_read, path_read, maintenance_read, contact_email_read, secrets_list, api_keys_list, project_files_list, usage_summary, signals_read, usage_overview, calls_read, notices_read and database_execute reads",
      "write": "project_create, project_sources_save, project_delete and database_execute changes"
    },
    "projectScope": "A project-scoped credential can act only on the existing project IDs it names, within the permissions it holds. It cannot create a project. Create projects from the owner's browser session or publish a folder with konae.",
    "refusals": "A tool outside this credential's list answers 'Unknown tool or insufficient permission.' and includes a remedy when available. Run konae login --browser --url <installation URL> --dir <folder> with any scope flags the operation needs. KONAE_MCP_TOKEN takes precedence over the saved CLI credential. Use session_inspect.can and projectIds from the client that will make the call. An expired token answers 401 with its expiry time and offers recovery steps for that credential.",
    "secrets": "bun run konae -- secret set <name> --dir <folder> [--use route|call|google] reads the value from stdin, so it stays out of the agent's context and argv. The owner pipes it in or types it at the hidden prompt. It reads the name back with secrets_list. secret list prints names and uses, never values. Prefer it to secret_set with the value as an argument."
  }
}
```
<!-- /walkthrough:guide -->

## 3. Or get an OAuth credential

An MCP client that speaks OAuth registers itself, sends the owner to the consent screen with PKCE, and exchanges the code for a one-hour token. Registration takes a name and the redirect URIs:

<!-- walkthrough:oauth-register -->
```sh
curl -i -X POST 'http://localhost:4173/oauth/register' -H 'content-type: application/json' --data '{"client_name":"Walkthrough agent","redirect_uris":["https://agent.example/callback"]}'
```

```text
HTTP 201
content-type: application/json

{"client_id":"<client id>","client_name":"Walkthrough agent","grant_types":["authorization_code"],"redirect_uris":["https://agent.example/callback"],"response_types":["code"],"token_endpoint_auth_method":"none"}
```
<!-- /walkthrough:oauth-register -->

A signed-out owner is sent to sign in first, and `returnTo` brings them back. A signed-in owner sees a consent screen that names the client and what the token grants. Approving redirects to the client with a code:

<!-- walkthrough:oauth-authorize -->
```sh
curl -i 'http://localhost:4173/oauth/authorize?client_id=<client id>&redirect_uri=https%3A%2F%2Fagent.example%2Fcallback&response_type=code&code_challenge_method=S256&code_challenge=<code challenge>&scope=read+write+publish+manage_users&resource=http%3A%2F%2Flocalhost%3A4173%2Fmcp&state=walkthrough'
```

```text
HTTP 303
location: /_konae/owner/login?returnTo=%2Foauth%2Fauthorize%3F<the same parameters, URL-encoded>
```

```text
Allow agent.example, a server on the internet, to use your Konae projects?
Allowing sends it an access token. Only continue if you started this sign-in from an agent you trust.
Client: Walkthrough agent Name not verified
Clients name themselves when they register, so Konae cannot confirm this one.
Token goes to: agent.example
Allow only if you recognise this address.
It may: Read: See your projects, their files and their data
Edit: Change project files and data
Publish: Publish your apps
Manage users: Decide who may sign in to your apps
For: One hour. After that it must ask again. You can revoke it sooner on your owner page.
On: All of your projects on localhost:4173
It cannot: See your password or create more tokens
```

```sh
curl -i -X POST 'http://localhost:4173/oauth/authorize' -H 'cookie: konae_owner_session=<owner session>' --data '<the same parameters>&csrf=<csrf>'
```

```text
HTTP 303
location: https://agent.example/callback?code=<authorization code>&state=walkthrough&iss=http%3A%2F%2Flocalhost%3A4173
```
<!-- /walkthrough:oauth-authorize -->

The client exchanges the code with its verifier:

<!-- walkthrough:oauth-token -->
```sh
curl -i -X POST 'http://localhost:4173/oauth/token' -H 'content-type: application/x-www-form-urlencoded' --data 'grant_type=authorization_code&client_id=<client id>&redirect_uri=https%3A%2F%2Fagent.example%2Fcallback&code=<authorization code>&resource=http%3A%2F%2Flocalhost%3A4173%2Fmcp&code_verifier=walkthrough-verifier-0123456789-0123456789-0123456789'
```

```text
HTTP 200
content-type: application/json

{"access_token":"<token>","expires_in":3600,"scope":"read write publish manage_users","token_type":"Bearer"}
```

```json
{
  "name": "session_inspect",
  "arguments": {}
}
```

```json
{
  "result": {
    "browserSession": false,
    "buildWorkerAvailable": false,
    "can": {
      "createTokens": false,
      "export_data": false,
      "manage_users": true,
      "projectBuild": true,
      "projectBuildCancel": true,
      "projectBuildRead": true,
      "projectBuildReview": true,
      "projectDependenciesEdit": true,
      "publish": true,
      "read": true,
      "write": true
    },
    "displayName": null,
    "managedBuilds": false,
    "ownerId": "<owner id>",
    "projectIds": [],
    "scopes": [
      "read",
      "write",
      "publish",
      "manage_users"
    ]
  }
}
```
<!-- /walkthrough:oauth-token -->

A client that redirects to another machine gets `read`, `write`, `publish` and `manage_users`. Exporting needs a token from `konae login`, with a password or with `--browser`:

<!-- walkthrough:oauth-scope -->
```sh
curl -i 'http://localhost:4173/oauth/authorize?client_id=<client id>&redirect_uri=https%3A%2F%2Fagent.example%2Fcallback&response_type=code&code_challenge_method=S256&code_challenge=<code challenge>&scope=read+export_data&resource=http%3A%2F%2Flocalhost%3A4173%2Fmcp&state=walkthrough' -H 'cookie: konae_owner_session=<owner session>'
```

```text
HTTP 400
content-type: application/json

{"error":"invalid_request","error_description":"Invalid scope. Request one or more of read, write, publish and manage_users, separated by spaces. Only a client that redirects to this machine, such as konae login --browser --export-data, may ask for export_data."}
```
<!-- /walkthrough:oauth-scope -->

## 4. Create the project

`init` writes an app folder into an empty folder, with a template in `app/` and `konae.json`. Dotfiles, such as the `.konae` folder `login` wrote, do not count, so the folder still counts as empty. `init` makes the project ID itself and calls no installation, so it needs no credential. The first `publish` registers the project on the installation. The project starts private, and its `signupPolicy` admits only people the owner invites.

<!-- walkthrough:init -->
```sh
bun run konae -- init --dir /tmp/orders --name Orders
```

```text
Created Orders in /tmp/orders. Run it with: konae dev --dir /tmp/orders
```

```sh
cat /tmp/orders/konae.json
```

```json
{
  "id": "<project id>",
  "name": "Orders",
  "slug": "orders",
  "visibility": "private",
  "signupPolicy": {
    "mode": "invitation",
    "allowlist": []
  },
  "signInMethods": [
    "password"
  ],
  "kernel": "<Kernel version>",
  "modules": {},
  "manifest": {
    "version": 1
  }
}
```

```sh
ls /tmp/orders /tmp/orders/app
```

```text
AGENTS.md
action-contract.md
actions.d.ts
app
compose.yaml
konae.json
package.json
scripts
tsconfig.json

actions.json
app.js
index.html
schema.sql
styles.css
```
<!-- /walkthrough:init -->

## 5. Run it on this machine

`dev` builds `dist/` and runs the `kernel` binary on the folder, with the folder's `data/` and no owner. It prints the app's URL. On an app that is not Open, it also prints the `kernel` binary's `invite` command for a test account. It starts the Kernel again when a file in `app/` changes. Stop it with Ctrl-C.

<!-- walkthrough:dev -->
```sh
bun run konae -- dev --dir /tmp/orders --port 8796
```

```text
http://orders.localhost:8796
```

```sh
curl -i 'http://orders.localhost:8796/'
```

```text
HTTP 200
content-type: text/html; charset=utf-8
```
<!-- /walkthrough:dev -->

## 6. Write the app

The app keeps orders that a shop posts to a signed webhook. App users sign in, see the orders and claim one, and the guard refuses a second claim of the same order. An accounting program reads the orders with an API key. `pages/about.html` is the second page and answers at `/about`.

<!-- walkthrough:files -->
```sh
cat /tmp/orders/app/index.html
```

```html
<main>
  <h1>Orders</h1>
  <p><a href="about">About this app</a></p>
  <button id="claim">Claim the oldest open order</button>
  <ul id="orders"></ul>
</main>
```

```sh
cat /tmp/orders/app/pages/about.html
```

```html
<!doctype html>
<html lang="en">
<head><meta charset="utf-8"><title>About Orders</title><link rel="stylesheet" href="styles.css"></head>
<body><main><h1>About</h1><p>Orders arrive from the shop's webhook. Members claim them.</p><p><a href="./index.html">Back</a></p></main></body>
</html>
```

```sh
cat /tmp/orders/app/styles.css
```

```css
body { font: 16px system-ui; max-width: 48rem; margin: 3rem auto; padding: 1rem; }
```

```sh
cat /tmp/orders/app/app.js
```

```js
const list = document.querySelector("#orders");
const user = await miniapp.auth.session();
if (user.role === "anonymous") await miniapp.auth.signIn();
async function show() {
  const orders = await miniapp.actions.call("orders.list");
  list.replaceChildren(...orders.map((order) =>
    Object.assign(document.createElement("li"), { textContent: `${order.external_id}: ${order.total} (${order.status})` })));
}
document.querySelector("#claim").addEventListener("click", async () => {
  const [open] = (await miniapp.actions.call("orders.list")).filter((order) => order.status === "open");
  if (!open) return;
  try { await miniapp.actions.call("orders.claim", { order: open.id }); } catch (error) { alert(error.message); }
  await show();
});
await show();
```

```sh
cat /tmp/orders/app/schema.sql
```

```sql
CREATE TABLE IF NOT EXISTS orders(
  id INTEGER PRIMARY KEY,
  external_id TEXT NOT NULL UNIQUE,
  total REAL NOT NULL,
  status TEXT NOT NULL DEFAULT 'open',
  claimed_by TEXT
);
```

```sh
cat /tmp/orders/app/actions.json
```

```json
{
  "version": 1,
  "actions": {
    "orders.receive": {
      "kind": "mutation",
      "access": "anonymous",
      "http": {
        "method": "POST",
        "path": "/hooks/orders",
        "signature": {
          "header": "X-Signature",
          "secret": "orders_webhook"
        }
      },
      "statement": "INSERT INTO orders (external_id, total) VALUES (?1, ?2) ON CONFLICT (external_id) DO NOTHING",
      "bindings": [
        {
          "source": "input",
          "key": "id",
          "type": "string",
          "maxLength": 64
        },
        {
          "source": "input",
          "key": "total",
          "type": "number"
        }
      ],
      "signal": {
        "name": "order.received",
        "properties": [
          "id"
        ]
      }
    },
    "orders.feed": {
      "kind": "query",
      "access": "anonymous",
      "http": {
        "method": "GET",
        "path": "/api/orders",
        "callers": [
          "key"
        ]
      },
      "statement": "SELECT id, external_id, total, status FROM orders WHERE (?1 IS NULL OR id > ?1) ORDER BY id LIMIT 100",
      "bindings": [
        {
          "source": "input",
          "key": "after",
          "type": "number",
          "nullable": true
        }
      ]
    },
    "orders.list": {
      "kind": "query",
      "access": "authenticated",
      "statement": "SELECT id, external_id, total, status FROM orders ORDER BY id LIMIT 50",
      "bindings": []
    },
    "orders.claim": {
      "kind": "mutation",
      "access": "authenticated",
      "guard": "This order is already claimed.",
      "statement": "UPDATE orders SET status = 'claimed', claimed_by = ?2 WHERE id = ?1 AND status = 'open'",
      "bindings": [
        {
          "source": "input",
          "key": "order",
          "type": "number"
        },
        {
          "source": "actor",
          "field": "id"
        }
      ],
      "signal": {
        "name": "order.claimed",
        "properties": [
          "order",
          "actor"
        ]
      }
    }
  }
}
```
<!-- /walkthrough:files -->

`contract` writes the Action Contract beside `konae.json`:

- `action-contract.json` and its JSON Schema.
- `action-contract.md`, to read.
- `actions.d.ts`, which types `miniapp.actions.call`.

<!-- walkthrough:contract -->
```sh
bun run konae -- contract --dir /tmp/orders
```

```text
Wrote the Action Contract for 4 actions to /tmp/orders/action-contract.json, with its schema and Markdown.
```
<!-- /walkthrough:contract -->

## 7. Set the signing secret, then publish

The first `dev` run wrote `http` as off because the folder had no route yet. The source now declares signed routes, so turn `http` on in `konae.json` before publishing.

<!-- walkthrough:http-module -->
```json
{
  "modules": {
    "http": {
      "on": true
    }
  }
}
```
<!-- /walkthrough:http-module -->

Build the edited app before publishing. The first publish refuses `orders.receive` because the project lacks its signing secret, `orders_webhook`.

<!-- walkthrough:publish-refused -->
```sh
bun run konae -- build --dir /tmp/orders
```

```text
Built dist/ with artifact digest <sha256>
```

```sh
bun run konae -- publish --dir /tmp/orders
```

```text
Action orders.receive signs with the secret orders_webhook, which is not set for this project. Set it with secret_set before publishing.
```
<!-- /walkthrough:publish-refused -->

A signing secret belongs to the project. The Kernel keeps it in the app folder's `data/secrets.sqlite`, never returns its value, and leaves it out of every export. Set it with `secret_set`:

<!-- walkthrough:secret -->
```json
{
  "name": "secret_set",
  "arguments": {
    "projectId": "<project id>",
    "name": "orders_webhook",
    "value": "walkthrough-orders-secret-0123"
  }
}
```

```json
{
  "result": {
    "name": "orders_webhook",
    "projectId": "<project id>",
    "updatedAt": <time ms>,
    "use": "route"
  }
}
```
<!-- /walkthrough:secret -->

`publish` builds the folder, uploads the release and applies it. On the first release it sends `signupPolicy` from `konae.json` as `initialSignupPolicy`, so the app starts as Invitation only. A visitor without a session gets the sign-in page on every path of a private app.

<!-- walkthrough:publish -->
```sh
bun run konae -- publish --dir /tmp/orders
```

```text
This first release names the app http://orders.localhost:4173, and every later release keeps that name. To use another name under the same suffix, run konae hostname --deployment <project id> --set <name> before you register Google sign-in or share links.
```

```json
{
  "name": "project_inspect",
  "arguments": {
    "projectId": "<project id>"
  }
}
```

```json
{
  "result": {
    "allowlist": [],
    "mode": "invitation"
  }
}
```

```sh
curl -i 'http://orders.localhost:4173/about'
```

```text
HTTP 200
content-type: text/html; charset=utf-8
```
<!-- /walkthrough:publish -->

## 8. Invite an app user

Inviting needs `manage_users`. A token from `login` without `--manage-users` is refused with the permission and the flag:

<!-- walkthrough:invite-refused -->
```sh
KONAE_EMAIL=agent@walkthrough.test KONAE_PASSWORD=walkthrough-agent-password bun run konae -- login --dir /tmp/publisher --url http://localhost:4173
```

```text
Saved a 24-hour MCP credential in .konae/credentials.json. Keep .konae out of Git.
```

```json
{
  "name": "app_invitations_create",
  "arguments": {
    "projectId": "<project id>",
    "emails": [
      "member@walkthrough.test"
    ],
    "idempotencyKey": "walkthrough-invite-1"
  }
}
```

```json
{
  "error": "Unknown tool or insufficient permission. app_invitations_create needs a credential with manage_users. Run konae login --browser --manage-users --url <installation URL> --dir <folder>, or use a token from token_create that includes it."
}
```
<!-- /walkthrough:invite-refused -->

Check that the installation sends email, then invite. Call `app_invitations_create` only when the owner asked for those invitations, because each one sends a message. A retry with the same `idempotencyKey` returns the first answer and sends nothing.

<!-- walkthrough:invite -->
```json
{
  "name": "mail_status",
  "arguments": {}
}
```

```json
{
  "result": {
    "transport": "development",
    "sending": true
  }
}
```

```json
{
  "name": "app_invitations_create",
  "arguments": {
    "projectId": "<project id>",
    "emails": [
      "member@walkthrough.test"
    ],
    "idempotencyKey": "walkthrough-invite-1"
  }
}
```

```json
{
  "result": {
    "deploymentId": "<project id>",
    "policy": "invitation",
    "results": [
      {
        "acceptUrl": "http://orders.localhost:4173/_konae/invitation#invitation=<invitation token>",
        "acceptable": true,
        "delivery": "local-mailbox",
        "email": "member@walkthrough.test",
        "expiresAt": <unix seconds>,
        "invitationId": "<invitation id>",
        "note": "No email left this server. The development mail transport writes the invitation to mailbox.jsonl in the Kernel's data directory instead of sending it. Send acceptUrl to the person yourself; it works once.",
        "status": "invited"
      }
    ]
  }
}
```
<!-- /walkthrough:invite -->

The invited person opens the link from the email. This installation uses the development mailbox, which writes each message to `mailbox.jsonl` in its data directory. The page the link opens reads the invitation, then posts the chosen password. That post creates the account and signs the new app user in. `auth_session` answers `role: "member"` for every signed-in account. The Kernel keeps no other role.

<!-- walkthrough:accept -->
```sh
tail -n 1 /tmp/kernel-a/mailbox.jsonl
```

```json
{"to":"member@walkthrough.test","purpose":"invitation","scope":"deployment:<project id>","link":"http://orders.localhost:4173/_konae/invitation#invitation=<invitation token>","expiresAt": <unix seconds>}
```

```sh
curl -i -X POST 'http://orders.localhost:4173/_konae/auth/invitation' -H 'content-type: application/json' --data '{"token":"<invitation token>"}'
```

```text
HTTP 200
content-type: application/json

{"result":{"app":"Orders","email":"member@walkthrough.test","status":"new-account"}}
```

```sh
curl -i -X POST 'http://orders.localhost:4173/_konae/auth/accept' -H 'content-type: application/json' --data '{"token":"<invitation token>","password":"walkthrough-member-password"}'
```

```text
HTTP 200
content-type: application/json

{"result":{"expiresAt": <unix seconds>,"user":{"name":"member@walkthrough.test","role":"member","userId":"<member id>"}}}
```

```text
set-cookie: konae_app_session=<app session>; ...
```
<!-- /walkthrough:accept -->

## 9. Use the app as the app user

The app user's calls go to the app's runtime endpoint, `/_konae/mcp` on the app's host, with the app session cookie. `miniapp.auth.session()` and `miniapp.actions.call()` in `app.js` make these calls. The second page answers at `/about`, and a path the artifact does not hold answers 404:

<!-- walkthrough:runtime -->
```json
{
  "name": "auth_session",
  "arguments": {}
}
```

```json
{
  "result": {
    "name": "member@walkthrough.test",
    "role": "member",
    "userId": "<member id>"
  }
}
```

```json
{
  "name": "actions_invoke",
  "arguments": {
    "name": "orders.list"
  }
}
```

```json
{
  "result": []
}
```

```sh
curl -i 'http://orders.localhost:4173/about' -H 'cookie: konae_app_session=<app session>'
```

```text
HTTP 200
content-type: text/html; charset=utf-8
```

```sh
curl -i 'http://orders.localhost:4173/missing' -H 'cookie: konae_app_session=<app session>'
```

```text
HTTP 404
content-type: text/html; charset=utf-8
```
<!-- /walkthrough:runtime -->

The shop signs each webhook with the secret over the timestamp, a fresh nonce, the method, the path, the query and the body. [Signatures](reference/routes-and-calls.md#signatures) shows the same signing in shell. The same signature twice is a replay, and an unsigned request is refused:

<!-- walkthrough:signed-route -->
```sh
curl -i -X POST 'http://orders.localhost:4173/hooks/orders' -H 'content-type: application/json' -H 'x-signature: t=<unix seconds>,n=walkthrough-nonce-1,v1=<hmac>' --data '{"id":"A-1","total":12}'
```

```text
HTTP 200
content-type: application/json

{"result":{"changes":1,"lastInsertId":1}}
```

```sh
curl -i -X POST 'http://orders.localhost:4173/hooks/orders' -H 'content-type: application/json' -H 'x-signature: t=<unix seconds>,n=walkthrough-nonce-1,v1=<hmac>' --data '{"id":"A-1","total":12}'
```

```text
HTTP 409
content-type: application/json

{"error":"replayed-signature"}
```

```sh
curl -i -X POST 'http://orders.localhost:4173/hooks/orders' -H 'content-type: application/json' --data '{"id":"A-1","total":12}'
```

```text
HTTP 401
content-type: application/json

{"error":"invalid-signature"}
```
<!-- /walkthrough:signed-route -->

The app user claims order 1. The second claim changes no row, so the Kernel answers the guard instead of `{ changes: 0 }`:

<!-- walkthrough:guard -->
```json
{
  "name": "actions_invoke",
  "arguments": {
    "name": "orders.claim",
    "input": {
      "order": 1
    }
  }
}
```

```json
{
  "result": {
    "changes": 1,
    "lastInsertId": 0
  }
}
```

```json
{
  "name": "actions_invoke",
  "arguments": {
    "name": "orders.claim",
    "input": {
      "order": 1
    }
  }
}
```

```json
{
  "refused": "This order is already claimed."
}
```
<!-- /walkthrough:guard -->

An upload is a transfer of at most the installation's per-file limit, 2 MiB by default, then `files_upload`. In a page, `miniapp.files.upload` sends the bytes in one `PUT /_konae/transfers/<id>` in place of the `transfer_write` blocks shown here. The file is private to the app user who uploaded it. `miniapp.files.url(fileId)` returns its path, `/_konae/files/<id>`, which that app user reads with the session cookie. A visitor of a private app gets 401 before any file is looked up.

<!-- walkthrough:file -->
```json
{
  "name": "modules_read",
  "arguments": {
    "projectId": "<project id>"
  }
}
```

```json
{
  "result": {
    "files": {
      "agentRule": "never",
      "message": null,
      "options": [
        {
          "default": null,
          "defaultLabel": "What the app sets for each file",
          "help": "By default only the uploader opens a file, unless the app makes it public. With All signed-in users, visitors lose the public files and the app can no longer upload public ones. Files a person sends over FTPS always stay private to that person.",
          "key": "fileAccess",
          "label": "Who can open uploaded files",
          "type": "enum",
          "valueLabels": {
            "app-users": "All signed-in users"
          },
          "values": [
            "app-users"
          ]
        }
      ],
      "permission": "publish",
      "requires": [
        "auth"
      ],
      "state": {
        "fileAccess": null,
        "on": false
      },
      "summary": "Small files stored by the Kernel for one Deployment. The app can share ordinary Files uploads among its users.",
      "switch": true,
      "uses": [
        "miniapp.files"
      ]
    }
  }
}
```

```json
{
  "name": "module_set",
  "arguments": {
    "projectId": "<project id>",
    "module": "files",
    "on": true,
    "expected": {
      "fileAccess": null,
      "on": false
    }
  }
}
```

```json
{
  "result": {
    "module": "files",
    "projectId": "<project id>",
    "state": {
      "fileAccess": null,
      "on": true
    }
  }
}
```

```json
{
  "name": "modules_read",
  "arguments": {
    "projectId": "<project id>"
  }
}
```

```json
{
  "result": {
    "files": {
      "agentRule": "never",
      "message": null,
      "options": [
        {
          "default": null,
          "defaultLabel": "What the app sets for each file",
          "help": "By default only the uploader opens a file, unless the app makes it public. With All signed-in users, visitors lose the public files and the app can no longer upload public ones. Files a person sends over FTPS always stay private to that person.",
          "key": "fileAccess",
          "label": "Who can open uploaded files",
          "type": "enum",
          "valueLabels": {
            "app-users": "All signed-in users"
          },
          "values": [
            "app-users"
          ]
        }
      ],
      "permission": "publish",
      "requires": [
        "auth"
      ],
      "state": {
        "fileAccess": null,
        "on": true
      },
      "summary": "Small files stored by the Kernel for one Deployment. The app can share ordinary Files uploads among its users.",
      "switch": true,
      "uses": [
        "miniapp.files"
      ]
    }
  }
}
```

```json
{
  "name": "transfer_begin",
  "arguments": {
    "size": 19,
    "sha256": "<sha256>"
  }
}
```

```json
{
  "result": {
    "chunkBytes": 65536,
    "expiresAt": <time ms>,
    "sha256": "<sha256>",
    "size": 19,
    "transferId": "<transfer id>"
  }
}
```

```json
{
  "name": "transfer_write",
  "arguments": {
    "transferId": "<transfer id>",
    "offset": 0,
    "data": "SW52b2ljZSBBLTE6IDEyLjAwCg=="
  }
}
```

```json
{
  "result": {
    "nextOffset": 19
  }
}
```

```json
{
  "name": "transfer_complete",
  "arguments": {
    "transferId": "<transfer id>"
  }
}
```

```json
{
  "result": {
    "complete": true,
    "sha256": "<sha256>",
    "transferId": "<transfer id>"
  }
}
```

```json
{
  "name": "files_upload",
  "arguments": {
    "transferId": "<transfer id>",
    "name": "invoice-a1.txt",
    "type": "text/plain"
  }
}
```

```json
{
  "result": {
    "createdAt": <time ms>,
    "id": "<file id>",
    "name": "invoice-a1.txt",
    "ownerId": "<member id>",
    "size": 19,
    "type": "text/plain",
    "visibility": "private"
  }
}
```

```sh
curl -i 'http://orders.localhost:4173/_konae/files/<file id>' -H 'cookie: konae_app_session=<app session>'
```

```text
HTTP 200
content-type: text/plain
```

```sh
curl -i 'http://orders.localhost:4173/_konae/files/<file id>'
```

```text
HTTP 401
content-type: application/json

{"error":"authentication-required"}
```
<!-- /walkthrough:file -->

## 10. Issue an API key

`api_keys_create` returns the key once. This key may call `orders.feed` and reads no files, so the private invoice answers 404 to it, the same as a missing file.

<!-- walkthrough:key -->
```json
{
  "name": "api_keys_create",
  "arguments": {
    "projectId": "<project id>",
    "name": "Accounting export",
    "actions": [
      "orders.feed"
    ],
    "files": []
  }
}
```

```json
{
  "result": {
    "actions": [
      "orders.feed"
    ],
    "createdAt": <time ms>,
    "files": [],
    "key": "<api key>",
    "keyId": "<key id>",
    "name": "Accounting export",
    "note": "The key appears only in this answer. Send it as Authorization: Bearer <key>."
  }
}
```

```sh
curl -i 'http://orders.localhost:4173/api/orders' -H 'authorization: Bearer <api key>'
```

```text
HTTP 200
content-type: application/json

{"result":[{"external_id":"A-1","id":1,"status":"claimed","total":12.0}]}
```

```sh
curl -i 'http://orders.localhost:4173/api/orders'
```

```text
HTTP 401
content-type: application/json

{"error":"authentication-required"}
```

```sh
curl -i 'http://orders.localhost:4173/_konae/files/<file id>' -H 'authorization: Bearer <api key>'
```

```text
HTTP 404
content-type: application/json

{"error":"File not found."}
```
<!-- /walkthrough:key -->

## 11. Check the app against its contract

`conform` calls every action through the runtime endpoint and the routes. It checks each answer and each refusal against `action-contract.json`. `--token` is the value of the app session cookie, `--key` is an API key, and `--secret` signs the webhook. It runs each mutation once, so point it at a test Deployment.

<!-- walkthrough:conform -->
```sh
bun run konae -- conform --url http://orders.localhost:4173 --contract /tmp/orders/action-contract.json --token <app session> --key <api key> --secret orders_webhook=<secret>
```

```text
PASS conform.undeclared: refuses an undeclared action. Refused with "Server action not declared.".
PASS orders.claim: answers a valid call. Refused with its guard: the generated input changed no row.
PASS orders.claim: refuses with its guard when no row changes. Refused with "This order is already claimed.".
PASS orders.claim: refuses a caller without a session. Refused with "Sign in to use Konae MCP.".
PASS orders.claim: refuses an undeclared input. Refused with "Unexpected action input: conformProbe".
PASS orders.claim: refuses a missing order. Refused with "Missing action input: order".
PASS orders.claim: refuses order when it is not a number. Refused with "order must be a number.".
PASS orders.feed: answers only on its route. Refused with "Action orders.feed answers only on its HTTP route, GET /api/orders.".
PASS orders.feed: answers GET /api/orders with an API key. Answered an empty array; no row to check the columns against.
PASS orders.feed: refuses a caller without a key or a session. Answered 401 "authentication-required".
PASS orders.feed: refuses HEAD. Answered 405; a HEAD answer carries no body.
PASS orders.feed: refuses an unknown API key. Answered 401 "invalid-api-key".
PASS orders.feed: refuses an undeclared input on the route. Answered 400 "Unexpected action input: conformProbe".
PASS orders.list: answers a valid call. Answered 1 row with the contract's columns.
PASS orders.list: refuses a caller without a session. Refused with "Sign in to use Konae MCP.".
PASS orders.list: refuses an undeclared input. Refused with "Unexpected action input: conformProbe".
PASS orders.receive: answers only on its route. Refused with "Action orders.receive answers only on its HTTP route, POST /hooks/orders.".
PASS orders.receive: answers POST /hooks/orders. Answered {"changes":1,"lastInsertId":2}.
PASS orders.receive: refuses a replayed signature. Answered 409 "replayed-signature".
PASS orders.receive: refuses an unsigned request. Answered 401 "invalid-signature".
PASS orders.receive: refuses a stale timestamp. Answered 401 "stale-timestamp".
PASS orders.receive: refuses an unknown API key. Answered 401 "invalid-api-key".
PASS orders.receive: refuses an undeclared input on the route. Answered 400 "Unexpected action input: conformProbe".
PASS orders.receive: refuses a body that is not JSON. Answered 400 "The request body must be a JSON object.".
PASS routes: refuses a POST to a path no action binds. Answered 405 "No route accepts POST on this path.".
25 passed, 0 failed, 0 skipped.
```
<!-- /walkthrough:conform -->

## 12. Read Usage and Signals

`usage_summary` reports what the Kernel allowed by day and each guard refusal under `refused`:

<!-- walkthrough:usage -->
```json
{
  "name": "usage_summary",
  "arguments": {
    "projectId": "<project id>",
    "from": "<today>",
    "to": "<today>"
  }
}
```

```json
{
  "result": {
    "from": "<today>",
    "to": "<today>",
    "totals": [
      {
        "count": 1,
        "kind": "action",
        "name": "orders.claim"
      },
      {
        "count": 2,
        "kind": "action",
        "name": "orders.list"
      },
      {
        "count": 1,
        "kind": "file_read",
        "name": ""
      },
      {
        "count": 2,
        "kind": "refused",
        "name": "orders.claim"
      },
      {
        "count": 2,
        "kind": "route",
        "name": "GET /api/orders"
      },
      {
        "count": 2,
        "kind": "route",
        "name": "POST /hooks/orders"
      },
      {
        "count": 1,
        "kind": "session",
        "name": ""
      },
      {
        "count": 1,
        "kind": "signup",
        "name": ""
      },
      {
        "count": 1,
        "kind": "upload",
        "name": ""
      }
    ]
  }
}
```
<!-- /walkthrough:usage -->

`signals_read` returns the Signals the actions recorded, newest first. `order.claimed` lists `actor`, so it holds the app user's ID:

<!-- walkthrough:signals -->
```json
{
  "name": "signals_read",
  "arguments": {
    "projectId": "<project id>"
  }
}
```

```json
{
  "result": {
    "nextCursor": null,
    "signals": [
      {
        "at": <time ms>,
        "name": "order.received",
        "properties": {
          "id": "<conform order>"
        }
      },
      {
        "at": <time ms>,
        "name": "order.claimed",
        "properties": {
          "actor": "<member id>",
          "order": 1
        }
      },
      {
        "at": <time ms>,
        "name": "order.received",
        "properties": {
          "id": "A-1"
        }
      }
    ]
  }
}
```
<!-- /walkthrough:signals -->

## 13. Export the app

Exporting needs `export_data`, which OAuth does not grant, so the OAuth token from step 3 is refused:

<!-- walkthrough:export-refused -->
```json
{
  "name": "project_export",
  "arguments": {
    "projectId": "<project id>"
  }
}
```

```json
{
  "error": "Unknown tool or insufficient permission. project_export needs a credential with export_data. Run konae login --browser --export-data --url <installation URL> --dir <folder>, or use a token from token_create that includes it."
}
```
<!-- /walkthrough:export-refused -->

`project_export` hands over the app folder. The `folder` download holds `konae.json`, `app/` and `dist/`. The database, the accounts, the files and the Usage store come with a manifest and one download per part of `data/`, captured under the app's locks. Read each download with `transfer_read` from offset 0 until `nextOffset` equals `size`, check the SHA-256, then `transfer_cancel` it.

<!-- walkthrough:export -->
```json
{
  "name": "project_export",
  "arguments": {
    "projectId": "<project id>"
  }
}
```

```json
{
  "result": {
    "downloads": {
      "database": {
        "chunkBytes": 4194304,
        "expiresAt": <time ms>,
        "sha256": "<sha256>",
        "size": 12288,
        "transferId": "<database download>"
      },
      "files": {
        "chunkBytes": 4194304,
        "expiresAt": <time ms>,
        "sha256": "<sha256>",
        "size": 3072,
        "transferId": "<files download>"
      },
      "identity": {
        "chunkBytes": 4194304,
        "expiresAt": <time ms>,
        "sha256": "<sha256>",
        "size": 167936,
        "transferId": "<identity download>"
      },
      "usage": {
        "chunkBytes": 4194304,
        "expiresAt": <time ms>,
        "sha256": "<sha256>",
        "size": 65536,
        "transferId": "<usage download>"
      }
    },
    "folder": {
      "chunkBytes": 4194304,
      "expiresAt": <time ms>,
      "sha256": "<folder sha256>",
      "size": "<folder size in bytes>",
      "transferId": "<folder download>"
    },
    "manifest": {
      "artifactVersion": "<artifact version>",
      "contents": [
        {
          "name": "database",
          "sha256": "<sha256>",
          "size": 12288
        },
        {
          "name": "identity",
          "sha256": "<sha256>",
          "size": 167936
        },
        {
          "name": "files",
          "sha256": "<sha256>",
          "size": 3072
        },
        {
          "name": "usage",
          "sha256": "<sha256>",
          "size": 65536
        }
      ],
      "createdAt": <time ms>,
      "dataVersions": {
        "actions": 2,
        "auth": 1,
        "calls": 1,
        "documents": 1,
        "file-intake": 1,
        "files": 2,
        "functions": 1,
        "usage": 1
      },
      "deploymentId": "<project id>",
      "excluded": [
        "app sessions",
        "verification, recovery and invitation links",
        "owner accounts, owner sessions and MCP credentials",
        "Data panel backups",
        "operator email and storage keys"
      ],
      "format": "konae-package",
      "modules": {
        "actions": {
          "on": true
        },
        "auth": {
          "on": true,
          "signInMethods": [
            "password"
          ],
          "signupPolicy": {
            "allowlist": [],
            "mode": "invitation"
          }
        },
        "calls": {
          "on": false
        },
        "documents": {
          "on": false
        },
        "file-intake": {
          "on": false
        },
        "files": {
          "fileAccess": null,
          "on": true
        },
        "functions": {
          "on": false
        },
        "http": {
          "on": true
        },
        "mcp": {
          "on": false
        },
        "ocr": {
          "on": false
        },
        "search": {
          "on": false
        },
        "seo": {
          "canonical": null,
          "image": null,
          "on": false
        }
      },
      "packageId": "<package id>",
      "projectId": "<project id>",
      "publishedRevision": 1,
      "released": {
        "actions": "{\n  \"version\": 1,\n  \"actions\": {\n    \"orders.receive\": {\n      \"kind\": \"mutation\",\n      \"access\": \"anonymous\",\n      \"http\": {\n        \"method\": \"POST\",\n        \"path\": \"/hooks/orders\",\n        \"signature\": {\n          \"header\": \"X-Signature\",\n          \"secret\": \"orders_webhook\"\n        }\n      },\n      \"statement\": \"INSERT INTO orders (external_id, total) VALUES (?1, ?2) ON CONFLICT (external_id) DO NOTHING\",\n      \"bindings\": [\n        {\n          \"source\": \"input\",\n          \"key\": \"id\",\n          \"type\": \"string\",\n          \"maxLength\": 64\n        },\n        {\n          \"source\": \"input\",\n          \"key\": \"total\",\n          \"type\": \"number\"\n        }\n      ],\n      \"signal\": {\n        \"name\": \"order.received\",\n        \"properties\": [\n          \"id\"\n        ]\n      }\n    },\n    \"orders.feed\": {\n      \"kind\": \"query\",\n      \"access\": \"anonymous\",\n      \"http\": {\n        \"method\": \"GET\",\n        \"path\": \"/api/orders\",\n        \"callers\": [\n          \"key\"\n        ]\n      },\n      \"statement\": \"SELECT id, external_id, total, status FROM orders WHERE (?1 IS NULL OR id > ?1) ORDER BY id LIMIT 100\",\n      \"bindings\": [\n        {\n          \"source\": \"input\",\n          \"key\": \"after\",\n          \"type\": \"number\",\n          \"nullable\": true\n        }\n      ]\n    },\n    \"orders.list\": {\n      \"kind\": \"query\",\n      \"access\": \"authenticated\",\n      \"statement\": \"SELECT id, external_id, total, status FROM orders ORDER BY id LIMIT 50\",\n      \"bindings\": []\n    },\n    \"orders.claim\": {\n      \"kind\": \"mutation\",\n      \"access\": \"authenticated\",\n      \"guard\": \"This order is already claimed.\",\n      \"statement\": \"UPDATE orders SET status = 'claimed', claimed_by = ?2 WHERE id = ?1 AND status = 'open'\",\n      \"bindings\": [\n        {\n          \"source\": \"input\",\n          \"key\": \"order\",\n          \"type\": \"number\"\n        },\n        {\n          \"source\": \"actor\",\n          \"field\": \"id\"\n        }\n      ],\n      \"signal\": {\n        \"name\": \"order.claimed\",\n        \"properties\": [\n          \"order\",\n          \"actor\"\n        ]\n      }\n    }\n  }\n}\n",
        "artifactDigest": "<sha256>",
        "contactEmail": "agent@walkthrough.test",
        "manifest": {
          "version": 1
        },
        "name": "Orders",
        "releasedAt": <time ms>,
        "schemaSql": "CREATE TABLE IF NOT EXISTS orders(\n  id INTEGER PRIMARY KEY,\n  external_id TEXT NOT NULL UNIQUE,\n  total REAL NOT NULL,\n  status TEXT NOT NULL DEFAULT 'open',\n  claimed_by TEXT\n);\n",
        "signInMethods": [
          "password"
        ],
        "signupPolicy": {
          "allowlist": [],
          "mode": "invitation"
        },
        "slug": "orders",
        "sourceDigest": "<sha256>",
        "visibility": "private"
      },
      "signInMethods": [
        "password"
      ],
      "signupPolicy": {
        "allowlist": [],
        "mode": "invitation"
      },
      "sourcesRevision": 1,
      "version": 1,
      "visibility": "private"
    },
    "sourcesAhead": false
  }
}
```

```json
{
  "name": "transfer_read",
  "arguments": {
    "transferId": "<identity download>",
    "offset": 0
  }
}
```

```json
{
  "result": {
    "data": "<base64 of the first 167936 bytes>",
    "nextOffset": 167936,
    "offset": 0,
    "sha256": "<sha256>",
    "size": 167936
  }
}
```
<!-- /walkthrough:export -->

## 14. Import on a second Kernel

The second installation needs its own owner and credential, the project under the same ID, and the signing secret, which an export leaves out. Without the secret, `release_plan` refuses the release as in step 7.

<!-- walkthrough:second-kernel -->
```sh
KONAE_EMAIL=agent@walkthrough.test KONAE_PASSWORD=walkthrough-agent-password KONAE_SETUP_KEY=walkthrough-second-installation-key bun run konae -- login --dir /tmp/orders-b --url http://localhost:4174 --manage-users
```

```text
Saved a 24-hour MCP credential in .konae/credentials.json. Keep .konae out of Git.
```

```json
{
  "name": "project_create",
  "arguments": {
    "projectId": "<project id>",
    "name": "Orders",
    "slug": "orders",
    "manifest": {
      "version": 1,
      "visibility": "private"
    }
  }
}
```

```json
{
  "result": {
    "id": "<project id>",
    "name": "Orders",
    "slug": "orders"
  }
}
```

```json
{
  "name": "secret_set",
  "arguments": {
    "projectId": "<project id>",
    "name": "orders_webhook",
    "value": "walkthrough-orders-secret-0123"
  }
}
```

```json
{
  "result": {
    "name": "orders_webhook",
    "projectId": "<project id>",
    "updatedAt": <time ms>,
    "use": "route"
  }
}
```
<!-- /walkthrough:second-kernel -->

Upload each component with `transfer_begin` and its `component` name, so the upload may be as large as that component's limit. The database is shown here. The identity, files and usage components go the same way.

<!-- walkthrough:import-upload -->
```json
{
  "name": "transfer_begin",
  "arguments": {
    "size": 12288,
    "sha256": "<sha256>",
    "projectId": "<project id>",
    "component": "database"
  }
}
```

```json
{
  "result": {
    "chunkBytes": 4194304,
    "expiresAt": <time ms>,
    "sha256": "<sha256>",
    "size": 12288,
    "transferId": "<database upload>"
  }
}
```

```json
{
  "name": "transfer_write",
  "arguments": {
    "transferId": "<database upload>",
    "offset": 0,
    "data": "<base64 of up to 4194304 bytes from offset 0>"
  }
}
```

```json
{
  "result": {
    "nextOffset": 12288
  }
}
```

```json
{
  "name": "transfer_complete",
  "arguments": {
    "transferId": "<database upload>"
  }
}
```

```json
{
  "result": {
    "complete": true,
    "sha256": "<sha256>",
    "transferId": "<database upload>"
  }
}
```
<!-- /walkthrough:import-upload -->

Build the folder, then upload a release payload. It holds the project, its visibility, the built files of `dist/`, and `initialPackage` with the manifest and the component uploads. `release_plan` checks every component before anything is created, and `release_apply` installs them. The Signup Policy comes from the export's manifest.

<!-- walkthrough:import-release -->
```sh
bun run konae -- build --dir /tmp/orders
```

```text
Built dist/ with artifact digest <sha256>
```

```json
{
  "project": {
    "id": "<project id>",
    "name": "Orders",
    "slug": "orders",
    "manifest": {
      "version": 1,
      "visibility": "private"
    },
    "files": "<path: text of every source file>"
  },
  "visibility": "private",
  "artifact": "<version 1, entrypoint index.html, and the text of every file in dist/>",
  "initialPackage": {
    "manifest": "<the manifest project_export returned>",
    "components": {
      "database": "<database upload>",
      "files": "<files upload>",
      "identity": "<identity upload>",
      "usage": "<usage upload>"
    }
  }
}
```

```json
{
  "name": "release_plan",
  "arguments": {
    "transferId": "<release upload>",
    "observedSourcesRevision": 0
  }
}
```

```json
{
  "result": {
    "artifactSha256": "<sha256>",
    "expectedRevision": 0,
    "expectedSourcesRevision": 0,
    "expiresAt": <time ms>,
    "firstRelease": true,
    "hostname": "orders.localhost",
    "planId": "<plan id>",
    "projectId": "<project id>",
    "schema": {
      "confirmation": null,
      "losses": [],
      "statements": []
    },
    "url": "http://orders.localhost:4174",
    "visibility": "private"
  }
}
```

```json
{
  "name": "release_apply",
  "arguments": {
    "planId": "<plan id>"
  }
}
```

```json
{
  "result": {
    "id": "<project id>",
    "hostname": "orders.localhost",
    "url": "http://orders.localhost:4174",
    "signupPolicy": {
      "allowlist": [],
      "mode": "invitation"
    }
  }
}
```
<!-- /walkthrough:import-release -->

Sessions and email links stay behind, so the app user signs in again with the same password and finds the same rows. The API key arrives revoked, with its name and scope, so the owner knows which program needs a new one.

<!-- walkthrough:import-check -->
```sh
curl -i -X POST 'http://orders.localhost:4174/_konae/auth/login' -H 'content-type: application/json' --data '{"email":"member@walkthrough.test","password":"walkthrough-member-password"}'
```

```text
HTTP 200
content-type: application/json

{"result":{"expiresAt": <unix seconds>,"user":{"name":"member@walkthrough.test","role":"member","userId":"<member id>"}}}
```

```json
{
  "name": "actions_invoke",
  "arguments": {
    "name": "orders.list"
  }
}
```

```json
{
  "result": [
    {
      "external_id": "A-1",
      "id": 1,
      "status": "claimed",
      "total": 12
    },
    {
      "external_id": "<conform order>",
      "id": 2,
      "status": "open",
      "total": 1
    }
  ]
}
```

```json
{
  "name": "api_keys_list",
  "arguments": {
    "projectId": "<project id>"
  }
}
```

```json
{
  "result": {
    "deploymentId": "<project id>",
    "keys": [
      {
        "actions": [
          "orders.feed"
        ],
        "createdAt": <time ms>,
        "files": [],
        "keyId": "<key id>",
        "name": "Accounting export",
        "revokedAt": <time ms>,
        "revokedReason": "import"
      }
    ]
  }
}
```
<!-- /walkthrough:import-check -->

## For people who change Konae

The command and answer blocks come from `tests/mcp-walkthrough.integration.test.ts`, which records two local Konae installations and a local `dev` app. A normal test run compares them with this page. Set `KONAE_WALKTHROUGH_WRITE=1` to regenerate the blocks. Do not edit the recorded blocks by hand.

- `src/lib/route-signature.ts` signs the webhook in step 9.
- `McpClient.upload(bytes, projectId, component)` in `src/mcp/client.ts` does the three calls of one component upload in step 14.

## Read next

- [MCP tools and guide topics](mcp-tools.md)
- [Routes and calls](reference/routes-and-calls.md)
- [Export and import](reference/export-and-import.md)
- [Edit the app's files with the CLI](guides/edit-files-with-the-cli.md)
- [Take the app elsewhere](guides/take-the-app-elsewhere.md)

# Call another service

Declare an action of `"kind": "call"` and the Kernel sends the request from its own process, retries it and runs a `then` mutation with the answer.

## Before you start

- **The `calls` module on.** Turn on `calls` with `module_set` before an outgoing call runs, then read it back with `modules_read`. It needs `actions` on. **Settings > Features** in the editor lists both.
- **The address of the service you call, and its secret or API key if it asks for one.** When you call a signed route of another app on this installation, use that app's route secret.

## Steps

1. **Declare the call.** It takes input bindings only, a `method` of `GET` or `POST`, a `url`, and a `body` that maps each body key to an input key or to a constant written `{ "value": ... }`. This is the starter app's call to its inbox app.

    ```json
    "status.escalate": {
      "kind": "call",
      "access": "authenticated",
      "method": "POST",
      "url": "http://inbox.localhost/hooks/events",
      "bindings": [
        { "source": "input", "key": "component", "type": "string", "maxLength": 40 },
        { "source": "input", "key": "changedAt", "type": "number" },
        { "source": "input", "key": "eventId", "type": "string", "maxLength": 100 },
        { "source": "input", "key": "severity", "type": "string", "maxLength": 10 },
        { "source": "input", "key": "title", "type": "string", "maxLength": 200 }
      ],
      "body": { "source": { "value": "starter" }, "id": "eventId", "severity": "severity", "title": "title" },
      "auth": { "secret": "inbox_events", "header": "X-Inbox-Signature" },
      "then": {
        "action": "status.escalated",
        "inputs": { "component": "/input/component", "changedAt": "/input/changedAt", "status": "/status", "filed": "/body/result/changes", "error": "/body/error", "failure": "/error" }
      }
    }
    ```

    For an outside service, use an `https://` URL. `http://` reaches only an app of this installation, such as `inbox.localhost` on a local one.
2. **Choose `auth`.** `{ "secret": "<name>", "header": "X-Inbox-Signature" }` signs the request with a signing secret, in `X-Konae-Signature` unless `header` names another. `{ "key": "<name>" }` sends the API key a secret holds as `Authorization: Bearer`.
3. **Set the secret.** Call `secret_set` with `"use": "call"`, or run `bun run konae -- secret set inbox_events --dir ./my-app --use call` from the app folder, which reads the value from stdin. A release whose call names an unset secret is refused, and the refusal names it. Without `"use": "call"` the Kernel refuses a value that another of your projects already holds as a route secret. A call secret verifies no route of its own app, so it may repeat the receiving app's route secret.

    ```json
    { "projectId": "<id>", "name": "inbox_events", "value": "<the receiving app's route secret>", "use": "call" }
    ```

4. **Declare the `then` mutation.** Set `access` to `anonymous` on the continuation because the Kernel runs it without a user session. Keep `status.escalate` authenticated. The Kernel reserves `status.escalated` for the call and refuses direct invocations. Omit HTTP routes and `actor` bindings from the continuation. Each of its inputs is a JSON pointer into `/ok`, `/status`, `/error`, `/body` or `/input`. This one records the answer.

    ```json
    "status.escalated": {
      "kind": "mutation",
      "access": "anonymous",
      "statement": "INSERT INTO escalations (component, changed_at, status, filed, error, answered_at) VALUES (?1, ?2, ?3, ?4, COALESCE(?5, ?6), ?7)",
      "bindings": [
        { "source": "input", "key": "component", "type": "string", "maxLength": 40 },
        { "source": "input", "key": "changedAt", "type": "number" },
        { "source": "input", "key": "status", "type": "number", "nullable": true },
        { "source": "input", "key": "filed", "type": "number", "nullable": true },
        { "source": "input", "key": "error", "type": "string", "maxLength": 200, "nullable": true },
        { "source": "input", "key": "failure", "type": "string", "maxLength": 40, "nullable": true },
        { "source": "kernel", "field": "now" }
      ]
    }
    ```

5. **Call it from the page.** It answers at once with `{ callId, queued: true }`.

    ```js
    const { callId, queued } = await miniapp.actions.call("status.escalate", {
      component, changedAt, eventId, severity, title
    });
    ```

## Check it worked

- Read the outbox with `calls_read` and the project's `projectId`. It lists calls newest first with their status (`pending`, `delivered` or `failed`), attempts, URL, error kind and what the `then` mutation did. In local test mode, `konae dev` captures each call for a synthetic reply. `bun run konae -- events --dir <folder>` lists the captured calls.
- Query the table the `then` mutation wrote. In the starter app, that is `status.escalations`.
- After `secret_set`, read the names back with `secrets_list`. After `release_apply`, read its receipt with `release_read` using the same `planId` and the `projectId`.

The editor preview answers `{ callId, queued: true }`, sends nothing and has no outbox. Try calls on `konae dev` or on a published Deployment. The app database carries the outbox, including pending calls. Put the source app in maintenance before exporting it for a move. [Delivery and the outbox](../reference/routes-and-calls.md#delivery-and-the-outbox) has the details.

## How it works

A call action runs no SQL. The page invokes it with `miniapp.actions.call`, and it answers `{ callId, queued: true }`. The Kernel then sends the request from its own process, so no secret reaches the page. This is the outbound door. For a service that calls your app, see [Receive a webhook](./receive-a-webhook.md).

The URL is https, or http to an app of this installation. It never names a private address, the editor's host, or a path under `/_konae`, `/oauth`, `/.well-known` or `/mcp`.

## Limits

- 20 calls queued per app in any 60 seconds, unless the installation sets `KONAE_CALLS_PER_MINUTE`.
- 10 seconds per attempt and 64 KiB per answer.
- 5 attempts for a network failure, a timeout, 408, 425, 429 or a 5xx, waiting 30 seconds, then 1, 2 and 4 minutes. Any other answer is final. A redirect is not followed.
- A Deployment in maintenance sends no call until it leaves maintenance.

## Read next

- [Receive a webhook](./receive-a-webhook.md)
- [Add a Server Action](./add-a-server-action.md)
- [Server Actions](../server-actions.md)
- [Preview and Deployment differences](../divergences.md)

# The Kernel authorizes app access and Konae authorizes owner tools

Status: accepted.

Anyone who can load a page can inspect and replay its requests. Shipping database credentials or a generic SQL endpoint would put authorization in the caller's hands. Relying on the host's access product would change the rules when an owner moves the app.

## Decision

### Runtime access

Visibility controls the shell, assets and SDK endpoint. Only an explicit `"public"` opens them to visitors. A private Deployment requires an app session. [Signup Policy](0003-an-account-proves-its-email-before-it-holds-a-session.md) controls account creation separately.

Visibility is a live setting, like the Signup Policy. We changed this on 2026-12-23, because making an app private used to publish the draft with it. The owner changes it with the `visibility` option of `auth`, and no release is involved. A release, an import or a restored backup can close an app and never opens one, so an old copy of the folder cannot expose it. A live restore refuses a point from when the app was public if the app is private now. An offline restore is the exception. It brings back the visibility of its [restore point](0021-historical-copies-run-per-app-in-object-storage.md#choose-the-restore-scope), and the operator checks the app before people return. The option stays out of the saved module state. The app's release settings already record visibility, and a second copy could disagree with them.

Pages reach rows through named Server Actions. The Kernel checks the Deployment, Runtime Actor, action access and bindings on every call. An app with personal rows must bind the actor on reads and writes. Visibility alone grants no access to private rows. Once a caller receives data, the caller can copy it.

| Caller | Access |
| --- | --- |
| Visitor on a public app | Anonymous actions, anonymous session state and public files. |
| Signed-in app user | The SDK uses the app session at `/_konae/mcp`. Each action and [file](0009-file-bytes-go-through-one-store-and-the-index-stays-with-the-app.md) keeps its own checks. |
| Outside service | [HTTP routes](0013-http-routes-take-named-callers-and-calls-leave-through-the-kernel.md) check their declared callers even on private apps. |
| App user's agent | [App MCP](../mcp-app-tools.md) exposes selected authenticated queries as read-only tools. |

### Owner access

The editor, build agent and external owner clients all call `/mcp`. Konae checks the owner's grant on the project and the tool's permission on every call. Runtime credentials grant no owner permissions. A refusal names the missing permission and login flag without disclosing project details.

The owner browser holds an HttpOnly session with all permissions. Other clients use scoped, expiring delegated tokens or OAuth with authorization code and PKCE. OAuth normally offers `read`, `write`, `publish` and `manage_users`. Only a client redirecting to `localhost` or `127.0.0.1` can also request `export_data`, so consent and receipt of the export token happen on the same machine. Clients read effective permissions from `session_inspect.can`.

Konae keeps at most 10,000 audit rows per owner for up to 30 days. One busy client can displace only its owner's history.

### Hosted code

Owner sign-in, OAuth and owner MCP reject requests from app origins before reading credentials. The Kernel forbids framing and allows inline scripts by artifact hash. The page can connect to its own origin and the origins in `connects`. HTTPS installations send HSTS. See [Isolation of hosted code](../architecture.md#isolation-of-hosted-code).

## Consequences

A public form can accept anonymous submissions without exposing a query over every submission. A [path address](0014-an-app-answers-on-its-hostname-a-custom-domain-or-a-path.md) shares an origin with other path addresses. Preview uses a private `MessageChannel` and test actors, so it cannot establish that production sessions or headers work.

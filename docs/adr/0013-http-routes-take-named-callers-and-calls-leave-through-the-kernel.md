# HTTP routes verify callers and outbound calls use an outbox

Status: accepted.

An app can receive a webhook without opening its private pages. It can also call another service without putting credentials in a browser. Both declarations live in `actions.json` and travel with the app.

## Decision

### Inbound routes

An anonymous query or mutation can bind a method and path through `http`. The Kernel resolves the caller before SQL and keeps the action's bindings, limits and guard. A route with restricted callers refuses invocation through the runtime endpoint, which would otherwise bypass the route's checks.

| Caller | Proof | Actor |
| --- | --- | --- |
| `signature` | Signature over the request | No user |
| `key` | Bearer token scoped to the Deployment and action | API key ID |
| `session` | Same-origin app session | App user ID |

Explicit `callers` must include `signature` exactly when a signature is declared. Without an explicit list, signed routes accept a signature or key. Unsigned routes accept a key or session on private apps and anyone on public apps. Only open GET routes send wildcard CORS. A page's `connects` controls its browser destinations independently of outbound call actions.

The owner sees an API key token once. The Kernel stores its SHA-256. A key grants only its route and [file scopes](0009-file-bytes-go-through-one-store-and-the-index-stays-with-the-app.md). It grants no runtime MCP or owner tools.

### Signatures and replay

Konae signs the timestamp, nonce, method, path, sorted query and raw body with HMAC-SHA256. The host can change behind a proxy. To prevent cross-app replay, Konae refuses reuse of a route secret across one owner's apps. A call secret can match another app's route secret. The Kernel checks each secret's declared use and never returns its value.

Shared vectors keep the two implementations consistent. Provider schemes cover `hmac-body`, `timestamped` and `svix`. Explicit `fields` map nested payloads onto inputs. See [Signatures](../reference/routes-and-calls.md#signatures) for the wire format, rotation and presets.

The Kernel records accepted signatures before execution and forgets them on failure so a sender can retry. Timestamped proofs expire with their window. Body-only MACs and Svix IDs stay in replay memory for 72 hours. A body-only MAC binds no path, so each route needs its own secret. A unique provider event ID in the app database protects against later repeats.

### Outbound calls

A `call` action declares a GET or POST, input mappings, optional authentication and a `then` mutation. It passes only declared inputs to the remote host. The Kernel checks the caller, queues the request in the app database and returns a call ID. The worker signs with a call secret or uses it as a bearer token. An inline send would hold the request open and lose work on restart.

Outside hosts require HTTPS. The Gate and Kernel reject credentials, fragments, IP literals and reserved internal names. On each attempt the worker checks every resolved address, connects to a checked public address and follows no redirects or environment proxy. Calls within the installation can use HTTP and pass through the same route checks as outside callers.

The worker retries transient failures within [delivery limits](../reference/routes-and-calls.md#delivery-and-the-outbox). Only the Kernel invokes `then` with the saved outcome and no actor. Recovering a continuation must not repeat the HTTP send. Live workers leave synthetic calls alone.

## Consequences

The [outbox moves with the app](0001-an-app-is-one-folder-that-the-kernel-serves-with-or-without-konae.md#export-and-import), including accepted requests and continuations. Maintenance pauses delivery. Preview reports a queued call without sending it. The Action Contract records schemes and fields so `konae conform` can sign its probes.

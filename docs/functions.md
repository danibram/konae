# Server functions

A Function is JavaScript or TypeScript that the Kernel runs for an HTTP request, a cron job, a File intake version or a [background job](#work-after-sign-out). Functions are experimental.

Start with a [Server Action](./server-actions.md). Use a Function when you need code between the request and the rows, such as parsing a payload, a loop or an npm package, or when several Actions must commit together. A Function cannot run SQL. It calls the Server Actions its declaration allows, and the Kernel checks each call against the caller as if the page had made it. [Server Actions or Functions](./what-konae-offers.md#server-actions-or-functions) shows how to choose.

The Kernel checks which Server Actions and module operations each invocation may call. The editor preview does not run Functions. `konae dev` and a Deployment need a Functions runner. The [operator guide](./operate.md#typescript-function-workers) describes runner setup and Linux requirements.

## Add a function

This example answers `GET /api/hello` with JSON. You can run it on a public app with the Functions module on.

1. **Turn on the module.** To run the example curl without signing in, make the app public and turn on `functions` in `konae.json`.

    ```json
    {
      "visibility": "public",
      "modules": {
        "functions": { "on": true }
      }
    }
    ```

2. **Declare the function.** Add `functions.json` to `app/`. This declaration exposes `GET /api/hello` without requiring auth or actions:

    ```json
    {
      "version": 1,
      "functions": {
        "hello": {
          "entry": "functions/hello.js",
          "methods": ["GET"],
          "mount": "/api/hello",
          "access": "anonymous",
          "actions": []
        }
      }
    }
    ```

3. **Write the handler.** Save it as `app/functions/hello.js`. It matches the mount in the declaration, and the Kernel passes the full mounted URL to it.

    ```js
    export function handle(request) {
      const url = new URL(request.url);
      if (request.method === "GET" && url.pathname === "/api/hello") {
        return Response.json({ message: "Hello from Konae" });
      }
      return new Response("Not found", { status: 404 });
    }
    ```

4. **Build and run it.** Run these from the app folder, with the paths of a runner and a preparer from the same build as your Kernel. On a Deployment, the Konae and standalone Kernel images configure both. For `konae dev`, build them from a Konae checkout as [For people who change Konae](#for-people-who-change-konae) shows. [Build and run](#build-and-run) has the details.

    ```sh
    konae build --dir .
    install -d -m 0700 .konae/wasm-cache
    KONAE_FUNCTIONS_RUNNER=/absolute/path/to/konae-functions-runner-wasm \
    KONAE_FUNCTIONS_PREPARER=/absolute/path/to/konae-functions-prepare \
    KONAE_FUNCTIONS_WASM_CACHE="$PWD/.konae/wasm-cache" \
    KONAE_FUNCTIONS_DEVELOPMENT=1 konae dev --dir .
    ```

5. **Call it.** Once `konae dev` reports the app URL, set `APP_URL` to that exact printed URL, including its local hostname, then call the mount:

    ```sh
    APP_URL='http://<the-exact-host-printed-by-konae-dev>'
    curl -i "$APP_URL/api/hello"
    ```

    Use the app's assigned host. A request to `127.0.0.1` with no matching `Host` header may select no app. This public example needs no session.

### Modules a function needs

- For HTTP Functions in an app without cron jobs, turn on `functions` in the app's module settings. For a local run, set these modules in `konae.json` under `modules`.
- A function with `access: "authenticated"` also requires `auth`.
- A function that names Server Actions requires `actions`.
- A private Deployment permits an anonymous Function declaration. It returns 401 to a caller without a session. Sign in to the app and open `/api/hello` to see the handler response. On a public Deployment that same route needs no session.

### Declaration rules

- Names start with an ASCII letter and contain at most 64 letters, digits, `_` or `-`.
- Each mount is an absolute path with nonempty ASCII segments. Mounts claim the exact path and its descendants. They cannot overlap another function, static route, or reserved Kernel path.
- Methods are a nonempty list of unique `GET` and `POST` values.
- Access defaults to `authenticated`. `actions` defaults to an empty list.
- The entry must name a source file under `app/functions/`.

Several HTTP Functions can use the same `entry`. Export one `handle` and route requests by `new URL(request.url).pathname`. Give each mount its own methods, access, and Server Actions in `functions.json`. The Kernel applies the declaration for the matched mount. The StarlingMonkey runner can reuse the prepared component when the bundled bytes match, and each request still gets a fresh instance.

When a function uses Server Actions, its allowlist can name queries and mutations without external effects. It cannot name actions with `notify`, `issue`, `signal`, `schedule`, `subscribe`, HTTP routes, grants, granted access, or a `then` target of an outgoing call. The build and Kernel check the declaration and artifact. The Kernel checks the allowlist, action schema, action access and actor bindings on every call.

## Call Server Actions from a function

To add this recipe, turn on `auth` and `actions` alongside `functions` in `konae.json` or the app's module settings. Add this entry to the `functions` object in `app/functions.json`, then save the handler as `app/functions/orders.ts`.

```json
"orders": {
  "entry": "functions/orders.ts",
  "mount": "/api/orders",
  "methods": ["GET", "POST"],
  "access": "authenticated",
  "actions": ["orders.list", "orders.create"]
}
```

Declare `orders.list` as an authenticated query with a `LIMIT`, and declare `orders.create` as an authenticated mutation with one string input named `title`, a maximum length of 120, and no external effects. [Add a Server Action](./guides/add-a-server-action.md) shows the `actions.json` bindings and SQL. The query's row fields and the mutation's `{ changes, lastInsertId }` result come from the Action Contract.

```ts
import type { FunctionContext } from "konae:functions";
import { actions } from "konae:actions";

export async function handle(request: Request, context: FunctionContext<"orders">): Promise<Response> {
  const client = actions(context);
  if (request.method === "GET") {
    const rows = await client.call("orders.list");
    return Response.json({ rows });
  }
  if (request.method !== "POST") return Response.json({ error: "method_not_allowed" }, { status: 405 });

  let input: unknown;
  try {
    input = await request.json();
  } catch {
    return Response.json({ error: "invalid_json" }, { status: 400 });
  }
  if (input === null || typeof input !== "object" || Array.isArray(input)) {
    return Response.json({ error: "invalid_input" }, { status: 400 });
  }
  const title = (input as { title?: unknown }).title;
  if (typeof title !== "string" || title.trim().length === 0 || title.length > 120) {
    return Response.json({ error: "invalid_title" }, { status: 400 });
  }

  const result = await client.call("orders.create", { title: title.trim() });
  return Response.json({ orderId: result.lastInsertId, changes: result.changes }, { status: 201 });
}
```

`FunctionContext<"orders">` exposes the Actions and module operations granted to that Function. Action inputs and outputs come from the Action Contract. Use `import type { FunctionContext } from "konae:functions"` for all Functions. Existing type imports and the `actions(context)` helper from `konae:actions` still work. The helper returns `context.actions`.

See [What each await guarantees](#what-each-await-guarantees) before combining an Action with other module operations in a POST.

## Read Files from a function

Turn on Files and add `"operations": ["files.open"]` to the HTTP function in `app/functions.json`. The Kernel checks that declaration and applies the same app user and file access rules it uses for Files requests. The example uses a function named `inspect`.

```ts
import type { FunctionContext } from "konae:functions"

export async function handle(request: Request, context: FunctionContext<"inspect">) {
  const fileId = new URL(request.url).searchParams.get("id")
  if (!fileId) return new Response(null, { status: 400 })
  const file = await context.files.open(fileId)
  if (file === null) return new Response(null, { status: 404 })

  const reader = file.body.getReader()
  try {
    const { value } = await reader.read()
    return Response.json({ name: file.name, size: file.size, firstByte: value?.[0] })
  } finally {
    await reader.cancel()
  }
}
```

`files.open` exposes the file's `id`, `name`, `type`, `size`, its logical `folder` when assigned, and a `ReadableStream<Uint8Array>` in `body`.

An invocation can open up to 16 live readers and 64 MiB of file contents in total. The Kernel forwards bytes in blocks of at most 64 KiB. Reads and action calls share the invocation deadline, and the runner may serve calls in sequence.

The export carries the grants, app accounts and Files contents. The destination Kernel needs a compatible runner and, for StarlingMonkey, a compatible preparer before it can activate the release.

## Compose Files, OCR and Documents

Add the operations the handler uses to its `operations` list in `app/functions.json`. Turn on the modules that own those operations. For an authenticated POST, the handler can use the document, file and OCR clients in sequence.

```ts
import type { FunctionContext } from "konae:functions"

export async function handle(request: Request, ctx: FunctionContext<"archive">) {
  const { title, requestId } = await request.json()
  const template = "#issue.title"
  const pdf = await ctx.documents.render(template, { title }, { name: "note.pdf" })
  const file = await ctx.files.save(pdf.name, pdf.body, {
    type: pdf.type,
    folder: "archive/notes",
    idempotencyKey: requestId,
  })

  const text = await ctx.ocr.scan(file.id)
  if (text !== null && text !== "") {
    await ctx.files.save("note.md", text, {
      type: "text/markdown",
      folder: "archive/notes",
      idempotencyKey: `${requestId}-text`,
    })
  }
  return Response.json({ id: file.id })
}
```

- Documents uses the installation's Typst renderer.
- Files accepts UTF-8 text, a `Uint8Array` or a byte stream.
- [OCR](./guides/extract-text-from-files.md) accepts a PDF or a supported image. The installation provides Poppler and Tesseract. Use `{ language: "spa+eng" }` as a second argument when those models are installed.

A folder is a relative path in the Files catalog. It travels with the file on disk and S3. Files URLs and blob keys use stable IDs. Write paths and folder names through the Files client. For a folder decided by an app policy, pass `{ to, input }` instead of `folder`. [Authorized destinations](./guides/upload-files.md#use-an-authorized-destination) explains the declaration.

The same deadline covers rendering, OCR and the handler. For local OCR workloads, configure `KONAE_FUNCTIONS_TIMEOUT_MS` to fit the expected document size. The installation can set `KONAE_OCR_LANGUAGES` to choose the default OCR language.

See [What each await guarantees](#what-each-await-guarantees) for the order of module calls, the Actions transaction and retries.

## Call a Function from a page

Add an optional `client` to an HTTP Function. The client uses the existing mount and method. If the Function declares both GET and POST, set `client.method` to the method the page should call. The handler still receives `Request` and returns `Response`.

```json
"client": {
  "input": { "id": "string" },
  "responses": {
    "200": { "path": "string", "fileId": "string" },
    "204": null
  }
}
```

```ts
const result = await miniapp.functions.call("scan-document", { id: fileId }, {
  idempotencyKey: attemptId,
})
if (result.status === 200) {
  status.textContent = `Text saved to ${result.data.path}.`
} else {
  status.textContent = "The document contained no readable text."
}
```

Declare required `string`, `number` or `boolean` fields. Use an empty object for no input fields. GET sends the fields in the query string and POST sends a JSON object. Use `null` for an empty 204 or 205 response. The build generates `function-client.d.ts` from the declaration.

The SDK uses the current app session and calls the usual HTTP route. It rejects an unexpected success status or JSON shape with `function.response-mismatch`. The client checks the response after the Kernel handles the request, so an Action may already have committed. HTTP 4xx and 5xx responses reject with their status and the Kernel's error code when supplied. For a POST with an Actions allowlist, keep the same `idempotencyKey` and input when retrying an intent. An already committed request still rejects with `409 idempotency_replay`. Read the result through an authorized query.

Call the Function from `konae dev` or a Deployment. The editor preview declines Function calls.

## Run a function on a cron schedule

Declare the cron in the Capsule and publish the app. The same release enables Functions. If the cron target names Server Actions, the release enables Actions as well. In **Settings > Features**, Server functions lists the published cron jobs. Over MCP, call `modules_read` and read `modules.functions.current.crons`.

For one SQL mutation on a fixed interval, a `schedule` on the mutation needs no runner. [Run work on a timer](./what-konae-offers.md#run-work-on-a-timer-schedule-or-cron) compares the two.

This job releases expired booking holds on weekday mornings. For a new app, copy each file below. For an existing app, add the table and merge the named entries into the corresponding JSON objects.

Add the booking holds table to `app/schema.sql`. Store both timestamps in Unix milliseconds.

```sql app/schema.sql
CREATE TABLE IF NOT EXISTS holds (
  id INTEGER PRIMARY KEY,
  expires_at INTEGER NOT NULL,
  released_at INTEGER
);
```

In `app/actions.json`, reserve the mutation for scheduled Functions with `"access": "scheduled"`. The Kernel supplies the current time. A second run leaves released holds alone. Scheduled Functions can also call Actions that allow anonymous access.

```json app/actions.json
{
  "version": 1,
  "actions": {
    "holds.expire": {
      "kind": "mutation",
      "access": "scheduled",
      "statement": "UPDATE holds SET released_at = ?1 WHERE released_at IS NULL AND expires_at <= ?1",
      "bindings": [{ "source": "kernel", "field": "now" }]
    }
  }
}
```

In `app/functions.json`, declare a Function with `"access": "scheduled"`. Leave out `mount` and `methods`. The Kernel calls this Function internally, so it has no HTTP route.

```json app/functions.json
{
  "version": 1,
  "functions": {
    "cleanup": {
      "entry": "functions/cleanup.ts",
      "access": "scheduled",
      "actions": ["holds.expire"]
    }
  }
}
```

In `app/crons.json`, name the job, its cron expression and the Function to run.

```json app/crons.json
{
  "version": 1,
  "crons": {
    "weekday-cleanup": {
      "cron": "0 8 * * 1-5",
      "function": "cleanup"
    }
  }
}
```

This runs at 08:00 UTC from Monday through Friday. The five fields are minute, hour, day of month, month and day of week. Use numbers, `*`, lists such as `1,3,5`, ranges such as `1-5` and steps such as `*/15`. Sunday is `0` or `7`. If both day fields are restricted, either can match. An app can declare up to 32 jobs.

Export the same `handle(request, context)` as an HTTP Function. The Kernel passes an empty POST request, the job ID as `cron` and the scheduled UTC time in Unix milliseconds as `scheduledAt` in the query string. `context.actor.userId` is null.

Save the handler as `app/functions/cleanup.ts`. The generated `FunctionContext<"cleanup">` type checks each call against the Function's allowlist.

```ts app/functions/cleanup.ts
import type { FunctionContext } from "konae:functions";

export async function handle(_request: Request, context: FunctionContext<"cleanup">) {
  await context.actions.call("holds.expire", {});
  return new Response(null, { status: 204 });
}
```

The Kernel checks jobs at minute boundaries and attempts each job at most once per matching minute. It starts checking a release at the next minute boundary. Jobs in one app run in ID order. If the Kernel is down, the app is paused or its previous batch is still running, missed minutes are skipped. A failed attempt waits for the next matching minute. Cron attempts appear under `scheduled` in Usage and in `konae events` as `cron:<id>`.

`konae dev` pauses the timer. Run a job with `konae test schedule cron:weekday-cleanup` using the configured Functions runner. App exports carry `app/crons.json` and the active schedule in the published Server Artifact.

### Edit a cron with an agent

In the editor, the build agent reads `/workspace/crons.json` and `/workspace/functions.json`. It creates a missing file with `write` or changes an existing entry with `edit_json`. Changing just the time uses the JSON Pointer `/crons/weekday-cleanup/cron`. The agent reads the edit back and runs `validate_capsule`. Apply saves the source change. Deploy puts the new schedule into effect.

An outside agent can also edit the local `app/` files, or read and save the draft with `project_sources_read` and `project_sources_save`. Use the source revision from the read when saving over MCP. Read the saved sources back before publishing. See [MCP tools and read-back](./mcp-tools.md#read-back-after-every-write).

## Write the handler

The builder bundles each entry and its dependencies into one ESM artifact. The Kernel requires the named export `handle` and refuses bundles with imports. Source imports must stay inside `app/`. External packages must be exact dependencies in `app/package.json`, with installed packages available to the builder.

The context is supplied on every call. `context.actor.userId` is the account ID authenticated when the Kernel admitted the request, or `null`. It is always present. That actor stays fixed for the invocation. `context.actions.call(name, input)` checks the action's access and bindings against that actor. The handler cannot pass an actor ID, SQL, cookies, or a session credential to that operation. Only `Accept` and `Content-Type` request headers reach the handler. Import `FunctionContext` as a type from `konae:functions` to type calls using the grants in `functions.json`.

For a no-framework function such as `hello.js`, `app/package.json` may be:

```json
{ "dependencies": {} }
```

The no-framework example needs no npm dependencies. The POST example uses only platform APIs. For the optional Hono version of `hello`, add this exact version to `app/package.json`:

```json
{ "dependencies": { "hono": "4.13.19" } }
```

The Hono version above matches the runtime fixture. Install your exact dependency versions and commit the package lock. The builder targets browser-platform ESM. It refuses Node.js modules outside the supported subset below, host modules, URL imports, dynamic imports it cannot bundle, and undeclared packages.

### With Hono

Hono is optional. Save this as `app/functions/hello.js` in place of the no-framework handler. Its adapter still exports the same `handle(request, context)` function:

```js
import { Hono } from "hono";
import { TrieRouter } from "hono/router/trie-router";

const app = new Hono({ router: new TrieRouter() });

app.get("/api/hello", (c) => {
  return c.json({ message: "Hello from Konae", userId: c.env.actor.userId });
});

export function handle(request, context) {
  return app.fetch(request, context);
}
```

`TrieRouter` builds its routes as they are registered, so they are ready before the first request. Hono's default router waits for the first request and would rebuild on every request. The mount path remains in the Request URL. Match it in the handler or use Hono's `basePath` with the full mount. The Kernel does not strip the mount or trim a trailing slash. Hono's `app.fetch` receives the Request and Konae context as its environment argument. `c.env` exposes that context.

### Node compatibility at build time

Both builders resolve this pinned subset before resolving npm packages. The provider build pins `unenv@2.0.0-rc.20`, `events@3.3.0`, `readable-stream@4.7.0` and `@noble/hashes@1.8.0`. The editor carries the generated provider bundle, and each app folder carries it with its local builder. The destination Kernel does not install these packages.

| Imports | Shipped behavior |
| --- | --- |
| `buffer` | `Buffer` and `SlowBuffer`; the injected global and imports share one implementation. |
| `events` | `EventEmitter` and `once`, including the callable CommonJS constructor. |
| `stream`, `stream/promises` | `Readable`, `Writable`, `Duplex`, `Transform`, `PassThrough`, `pipeline` and `finished` from `readable-stream`. |
| `stream/web` | The runner's Web stream constructors. |
| `util`, `util/types` | The pinned unenv exports used by the supported subset. |
| `path`, `path/posix` | POSIX path string functions. |
| `url` | Runner `URL` constructors and string based URL helpers. |
| `crypto` | Incremental SHA-1/SHA-2 `createHash` and `createHmac`, `getHashes`, and runner backed `randomBytes` and `randomUUID`. |
| `assert`, `assert/strict`, `querystring` | The pinned unenv implementations. |
| `string_decoder` | Streaming UTF-8 `StringDecoder`. Other encodings refuse when used. |
| `process` | A frozen empty `env` and FIFO microtask `nextTick`. A free `process` reference uses the same object. |
| `timers`, `timers/promises` | Web timer functions and promise `setTimeout`. |
| `async_hooks` | Import stubs for `AsyncLocalStorage` and `AsyncResource`; construction refuses. |

The builders refuse `fs`, `net`, `tls`, `http`, `https`, `http2`, `child_process`, `worker_threads`, `dgram`, `cluster`, `vm`, and other unlisted Node built-ins, including their subpaths. The refusal code is `function.node-module-unsupported`. Both validation doors use the message `Server functions cannot import the Node.js module node:<name>.` Explicit package imports such as `process/` still resolve as npm packages.

The subset describes build availability. It does not add APIs to the configured runner. For example, `crypto.randomBytes` needs the runner's WebCrypto support, and timers need runner timer support. Check the runner's API coverage before relying on a bundled package at request time.

## Build and run

`konae build` and the exported folder's `npm run build` check declared TypeScript entries and the files they import. The check includes these entries even if `tsconfig.json` omits them. A folder without `tsconfig.json` uses Konae's compiler defaults.

The examples name `app/functions/hello.js` and `app/functions/orders.ts`. Run the installed CLI from the app directory with `konae build --dir .` and `konae dev --dir .`, as step 4 of [Add a function](#add-a-function) shows. The no-framework example needs no package dependencies. The Hono example has an exact dependency in `app/package.json`. The normal build produces public `dist/` files and a separate `server/` directory with bundled functions. The Kernel serves only `dist/` to browsers. `konae dev` builds the same server artifact and runs it through the configured runner.

Run installation commands from the folder containing `konae.json`. Use `npm ci --prefix app` when `app/package-lock.json` exists, or `npm install --prefix app` otherwise. If this folder also has a root `package-lock.json` for its build tools, run `npm ci` here too.

Use the runner, preparer and Kernel from the same build. StarlingMonkey is the default. To serve with deno_core, set `KONAE_FUNCTIONS_RUNNER_KIND=deno` and point `KONAE_FUNCTIONS_RUNNER` at the deno binary. When a preparer is installed, both runners use its initialization check in the Validation Gate, in `konae dev` and at publish. A standalone deno installation without the helper can serve functions. Its candidate check reports preparation as unchecked. To run against a Konae checkout instead of the installed CLI, see [For people who change Konae](#for-people-who-change-konae).

Local development uses RSS polling. For production worker isolation and requirements for each runner, see [Operate an installation](./operate.md#typescript-function-workers). The editor preview does not execute functions.

### What the runtime offers

Functions expose the Web Request and Response APIs, request-scoped timers and supported Web Crypto operations. WebAssembly and the Cache API are absent. Calling `fetch` or `AbortSignal.timeout()` refuses with `unsupported_runtime_api`. Use a call action for outbound HTTP. Return a Web `Response` or the runner refuses with `invalid_response`. The Kernel owns response framing. Hono routing and ETag with a supplied digest work. Hono streaming helpers that set framing headers need adaptation.

Every request starts in a fresh instance from the state the function's top-level code leaves, so a value a handler changes does not reach the next request. StarlingMonkey runs the top-level code once, when the Kernel prepares the version. deno_core runs it again for each request. Work a library defers to its first call runs again on every request, and StarlingMonkey runs it without a JIT. Build routers, schemas and lookup tables at the top level. Top-level clock reads use the Unix epoch. Read the clock inside `handle` for request time and use Server Actions for durable state. The Kernel cancels timed-out requests at the runner boundary. The handler's `request.signal` is a Web signal, but Kernel cancellation does not dispatch an abort event to it.

Authenticated functions require a valid app session from a same-origin client. Functions do not accept Konae owner credentials or app API keys.

## Identity, actions and request rules

The Kernel authenticates the request before it starts the function. An HTTP client needs an app user session to call an authenticated Function. Anonymous functions may run without one on a public Deployment. The module must be on, the runner must be available, the method and mount must match, and the caller must pass the deployment's request protections. An app API key is refused for Functions. A disabled module or a path that matches no function does not create a worker. The Kernel starts a worker on the first admitted request and retires it after its idle timeout.

The handler sees `context.actor.userId`, with `null` for an anonymous request. The Kernel checks each action's access and bindings against the actor fixed at request admission. Keep row access rules in `actions.json`, and do not trust a user ID from the request body. A `GET` function may call queries only. The Kernel keeps the HTTP `Idempotency-Key` private to the invocation.

### Work after sign-out

For a single retained file, a [scheduled Intake Function](./file-intake.md#publish-markdown-without-a-session) can compute Markdown without an app user. The Kernel saves the result and runs the declared publication mutations.

For a queue of private jobs, the operator can [authorize one account](./operate.md#let-a-trusted-app-process-work-after-sign-out) to run an authenticated POST Function after sign-out. The Kernel supplies that account's ID in `context.actor.userId`. Check the actor, job version and lease in your Actions. A signed-in client can call the same route with the same query parameters.

The grant stays on the installation. Review the [background work decision](./adr/0029-background-work-for-an-app-account.md) before moving the queue or changing its processor.

### Retry a POST after a lost response

```mermaid
flowchart TB
  A["Repeat the original POST<br/>with the same key"] --> B{"Receipt found?"}
  B -->|Yes| C["409 idempotency_replay<br/>Query the saved result"]
  B -->|No| D["Run the handler"]
  D -->|Valid success| E["Commit rows<br/>and receipt together"]
  D -->|Action fails| F["Roll back<br/>pending rows"]
```

For a POST with an Actions allowlist, keep the same actor, Function, request and `Idempotency-Key`. A replay tells you the first attempt committed. Read the result through an authorized query. A changed request under a committed key returns `409 idempotency_conflict`. Files saved before an Action failure survive the rollback.

### What each await guarantees

<!-- BEGIN function await contract -->

An HTTP POST with an Actions allowlist requires an `Idempotency-Key` of 1 to 128 visible ASCII bytes. Consume the full request body before the first Action. The first Action opens the write transaction even when it is a query. Finish Files, OCR and Documents calls and stream reads before it. The Kernel closes the module streams and refuses further module I/O with `function.files-after-action`.

A GET in a recovery-protected app takes the database lock exclusively on the first Action. Finish module I/O and close the streams before that query.

#### `actions.call`

Returns rows for a query or the changes reported by a mutation. Later Actions in the same POST see those changes.

The Kernel commits pending mutations and the request receipt together after a valid response below 400 within the deadline. Action failures, handler errors, invalid responses and status 400 or higher roll back pending changes. A timeout before commit rolls back pending changes. A caught Action error still aborts the transaction.

For an HTTP POST, retry the same method, path, permitted headers and body with the same HTTP `Idempotency-Key`. A confirmed receipt returns `409 idempotency_replay`. Reusing the key for a different request returns `409 idempotency_conflict`. For `409 mutation_outcome_unknown`, repeat the original request with the same key.

#### `files.open`

Opens a reader for an authorized file and returns metadata with a byte stream. Returns `null` for a missing or unreadable file. Intake can only open its accepted file or its email attachments.

Read the stream to receive its bytes. Cancel it when finished early. The reader belongs to the invocation.

Open the file again before the Action boundary. The Kernel checks current file access each time.

#### `files.save`

Returns the file ID and metadata after Files confirms the bytes and catalog entry.

Files commits independently. A later Action refusal, handler error, or response with status 400 or higher leaves the file saved.

Reuse the same `idempotencyKey` in `files.save` with the same actor, bytes and options. Files returns the original ID while the entry exists and the current policy permits the save. The same key with changed bytes or options returns `409 function.files-save-conflict`.

#### `ocr.scan`

Pass a file ID for text or `{ id, first, last }` for a [page report](./guides/extract-text-from-files.md#read-a-page-range) with text and extraction method per page. Both forms use the `ocr.scan` grant. An HTTP Function gets `null` for a missing or unreadable file. An Intake Function can scan its accepted file or its email attachments. Other IDs return `null`.

The scan returns its result to the handler. The app decides whether to store it.

Call again with the same ID and options to run OCR again. The Kernel checks access to the input on each call.

#### `documents.render`

Returns metadata and a byte stream for the rendered PDF.

The rendered PDF belongs to the invocation. Call `files.save` to publish a file or use a Documents issue Action outside the Function to record an issuance.

Call again with the same inputs to render a new PDF. To retry saving a PDF, reuse the same file save key, bytes and options.

<!-- END function await contract -->

The Kernel authenticates each retry before looking up its receipt. A confirmed replay returns 409. Read the result through an authorized Function or Server Action. New receipts retain the request fingerprint and a fixed marker. Older receipts remain readable.

### Request state and workers

You can keep `const params = new URL(request.url).searchParams` across an `await`. For example, after `await request.arrayBuffer()`, `params.getAll("tag")` still returns every `tag` in the query, in order.

Each request gets fresh JavaScript state, even when the Kernel reuses the worker process. The runner drops that state as soon as it sends the response, so no global, timer or allocation outlives its request. Use Server Actions to commit rows in the app database. Files saves are independent. A saved file survives a later SQL rollback. The supervisor can kill a worker that fails to respond to cancellation.

A worker that retires runs no app code. The supervisor kills and reaps the process. The runner calls only `handle`, so an export named `shutdown` is an ordinary export that never runs. Killing a worker does not roll back a transaction that already committed.

## Separate limits

The HTTP request body limit is 100,000,000 bytes (decimal). The Kernel counts bytes received, including chunked bodies without `Content-Length`. It forwards the body in chunks up to 64 KiB and keeps at most 8 MiB of pending request chunks across active functions. The limit does not reserve a 100 MB buffer or spool the body to disk. A full pending-body budget fails with `503`, and an oversized body fails with `413`. The deadline covers upload, queueing, initialization, IPC and handler work.

The Kernel admits up to 64 requests across the installation and eight per Deployment. Set the limits with `KONAE_FUNCTIONS_ADMISSION` and `KONAE_FUNCTIONS_DEPLOYMENT_ADMISSION`. When either limit fills, the Kernel returns `503 queue_full`. Authenticated Functions check access before admission. Anonymous Functions on public apps can reserve admission before reading the body.

`KONAE_FUNCTIONS_INSTANCES` sets the installation worker limit, eight by default. `KONAE_FUNCTIONS_APP_SLOTS` sets the worker limit per Deployment, two by default. A slow upload can hold one worker while its handler waits for body chunks. The other app slot stays available. Admitted requests wait for a worker slot in arrival order until one becomes free or the request deadline expires. Mutating Functions with declared Actions use at most half of a Deployment's worker slots at once (at least one, at most four) so reads keep worker headroom under write load.

See [Konae Functions and Next.js HTTP performance](architecture/functions-next-comparison.md) for measured API latency and the effect of these limits on a local workload.

Other limits remain independent.

| Limit | Value |
| --- | --- |
| HTTP and cron deadline, `KONAE_FUNCTIONS_TIMEOUT_MS` | Positive milliseconds, `1000` by default |
| Intake and background deadline, `KONAE_PROCESSING_TIMEOUT_MS` | Defaults to the Functions deadline. Set 1 to 300,000 ms. A background grant sets the app's deadline for both kinds of work within that limit. Each phase gets its own deadline. |
| How long an unused worker stays alive, `KONAE_FUNCTIONS_IDLE_MS` | Milliseconds, `60000` by default |
| Worker heap and RSS | 64 MiB heap and 256 MiB RSS by default |
| One serialized action operation | 1 MiB after JSON escaping, at most 64 operations |
| One query | 1,000 rows and 2 MiB |
| Response body and its serialized validation envelope | 1 MiB |
| Response headers | 16 KiB |
| Functions per app | 32 |
| One bundle | 1 to 1,048,576 UTF-8 bytes |
| All bundles | 8,388,608 bytes |
| `server/manifest.json` | 262,144 UTF-8 bytes, including hashes |

JSON parsing can allocate the full request and exceed the worker limits. New receipts do not retain response bodies. Uploaded files use their own limits. See [ADR-0017](./adr/0017-typescript-functions-and-wasm-runner.md#bounded-streaming-ipc-and-worker-limits) and [Limits](./limits.md).

Function response bodies must be valid UTF-8. Use text or JSON for responses and the Files module to serve binary files. The runner refuses bytes that cannot be decoded as UTF-8.

## Export and move an app

The export carries `app/functions.json`, source files and package metadata, the published `server/` bundles, app data and app accounts. The `server/` bundle is separate from public `dist/`. Session tokens, installation secrets and background grants do not travel.

When the published artifact contains functions, `compose.yaml` selects the StarlingMonkey runner and preparation helper in the matching Kernel image. The destination Kernel prepares the bundles in its own cache before it serves the app. Copy `.env.example` to `.env`, then run `docker compose up -d`. The generated Compose file keeps the original service settings when the published artifact has no functions.

Build or publish the app again after changing its function source. The source tree, published bundle and current deployment can therefore represent different revisions until a successful publish.

Read [Take the app elsewhere](./guides/take-the-app-elsewhere.md) for the full export and import flow. Functions require the destination operator to configure a compatible runner before requests can execute.

## Compatibility and failure boundaries

The app author chooses exact npm dependency versions. The builder bundles installed packages into ESM. The runtime does not resolve npm packages at request time. Packages that require Node builtins, native addons, host modules, network access, or unsupported Web APIs will not work just because npm can install them. Hono is an optional framework dependency, not a runtime requirement.

The Kernel returns a refusal if Functions are off, a dependency module is off, the runner is unavailable, the IPC pair does not match, the handler calls an undeclared action, the action is refused, the request exceeds a limit, or the execution deadline expires. If a worker fails to acknowledge cancellation, the Kernel kills and reaps it before releasing the app slot. A function app needs a matching Wasm runner, preparer and cache on the default path. The product images configure these. For deno_core, select it explicitly and follow its cgroup requirements. [Operate an installation](./operate.md#typescript-function-workers) lists both policies. Functions remain experimental. [The architecture record](./adr/0017-typescript-functions-and-wasm-runner.md) states the implementation boundary and evidence status.

## For people who change Konae

From a Konae checkout, use its CLI script and Kernel binary as a pair. Build the Kernel from that checkout before running these commands. Follow the [preparer job](../.github/workflows/functions-runner.yml) to install the pinned preparation tools and build the preparer. The Wasm runner needs Rust 1.95.

On Linux, run `kernel-rs/functions-runner-wasm/linux-cargo.sh build --release --locked` from the repository root. This is the build in the release image. The script needs GNU patch, tar and sha256sum. It checks the pinned Wasmtime archive, applies the [open file patch](../kernel-rs/functions-runner-wasm/wasmtime-open-file.patch) in a temporary directory and builds against that copy. When Linux supports `PAGEMAP_SCAN`, the worker maps the initial memory from the Kernel's read-only file descriptor and copies only the pages a request writes. The Kernel process that compiles the component and the worker that loads it need the same access to `PAGEMAP_SCAN`. If they differ, Wasmtime refuses the component and the request returns 502 with code `worker_execution_failed`.

On macOS, run `cargo build --release --locked --manifest-path kernel-rs/functions-runner-wasm/Cargo.toml`. This build uses stock Wasmtime and copies the initial memory for each request. Both builds create a new Store and instance per request. They have different native cache keys.

```sh
KONAE_REPO=/path/to/konae
APP_DIR=/path/to/my-app
bun "$KONAE_REPO/scripts/konae.ts" build --dir "$APP_DIR"
install -d -m 0700 "$APP_DIR/.konae/wasm-cache"
KONAE_KERNEL_BIN="$KONAE_REPO/kernel-rs/target/debug/kernel" \
KONAE_FUNCTIONS_RUNNER=/absolute/path/to/konae-functions-runner-wasm \
KONAE_FUNCTIONS_PREPARER=/absolute/path/to/konae-functions-prepare \
KONAE_FUNCTIONS_WASM_CACHE="$APP_DIR/.konae/wasm-cache" \
KONAE_FUNCTIONS_DEVELOPMENT=1 \
bun "$KONAE_REPO/scripts/konae.ts" dev --dir "$APP_DIR"
```

## Read next

- [What Konae offers](./what-konae-offers.md#server-actions-or-functions), when to pick a Function
- [Server Actions](./server-actions.md)
- [Run work on a schedule](./guides/run-work-on-a-schedule.md)
- [Operate an installation](./operate.md#typescript-function-workers), runner setup
- [Limits](./limits.md)

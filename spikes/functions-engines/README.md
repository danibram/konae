# Engine probes

Two small programs measure how much CPU a JavaScript engine needs per request when no state may pass from one request to the next. They answer the read of 20 rows with the guest code of the Konae runners and without a Kernel, a pipe or a sandbox. [Functions engines](../../docs/architecture/functions-engines.md) compares their results.

`v8-context` embeds V8 and starts from a snapshot of the realm. `quickjs-arena` embeds QuickJS-ng, keeps all its memory in one arena and copies that arena back before each request.

## Run them

1. Build the JavaScript bundles:

   ```sh
   cd spikes/functions-engines/v8-context
   npm ci --prefix app
   node app/build.mjs
   ```

2. Measure V8 with a new context per request, with a realm that runs the app again in each request, and with a frozen realm:

   ```sh
   cargo build --release --locked
   ./target/release/v8-context-probe app/out/full.js fresh 10000
   ./target/release/v8-context-probe app/out/realm.js,app/out/app-trie.js reuse 10000
   ./target/release/v8-context-probe app/out/realm-frozen.js,app/out/app-trie.js reuse 10000
   ```

3. Measure QuickJS-ng with the arena restored for each request:

   ```sh
   cd ../quickjs-arena
   cargo build --release --locked
   ./target/release/quickjs-arena-probe ../v8-context/app/out/realm.js,../v8-context/app/out/app-trie.js fresh 1500
   ```

Each program prints the median of five samples and their range. The `leaks` mode runs `app-leaky.js` twice and prints what the second request found of the first.

`app-plain.js` answers without Hono. `app-hoisted.js` takes Hono from the realm, so its state passes between requests. Its number is a limit, and no Konae runner works that way.

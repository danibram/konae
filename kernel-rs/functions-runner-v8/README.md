# Experimental V8 runner, archived

This runner embeds V8 through the `v8` crate and runs Konae Functions over the same private protocol as the StarlingMonkey runner. It never shipped. On 24 December 2026 the owner kept StarlingMonkey as the only engine in `main` and archived this code in the branch `archive/functions-v8-runner`.

[Functions engines](../../docs/architecture/functions-engines.md) has the design, the measurements and the defects that two reviews found.

## Why it did not ship

- A new context per request keeps the Functions contract, and it is slower than StarlingMonkey on x86.
- One frozen realm between requests is close to Next.js. It moves the separation between requests from the engine to a list of frozen objects that we would maintain, and [ADR-0017](../../docs/adr/0017-typescript-functions-and-wasm-runner.md) does not allow that.
- Somebody would have to follow the security releases of V8.

## Known limits

- With the frozen realm, a Function that changes built-in objects and catches the error keeps failing on every request. Hono catches errors to answer 500.
- The tests look for objects that one request can use to reach the next one. They cannot prove that there is none.
- The runner ran in Docker with the default security profile and never on a production host.

## Build and test

Use Rust 1.95. The build bundles the Web APIs with pinned npm packages, so install them first in a folder of their own and point `KONAE_STARLING_TOOLS` at it.

```sh
mkdir -p /tmp/konae-v8-tools
npm install --prefix /tmp/konae-v8-tools --save-exact esbuild@0.25.12 web-streams-polyfill@4.5.1
export KONAE_STARLING_TOOLS=/tmp/konae-v8-tools
cargo test --release --locked --manifest-path kernel-rs/functions-runner-v8/Cargo.toml
cargo build --release --locked --manifest-path kernel-rs/functions-runner-v8/Cargo.toml
```

Start the Kernel of this branch with `KONAE_FUNCTIONS_RUNNER_KIND=v8` and `KONAE_FUNCTIONS_RUNNER` set to the absolute path of the binary. `KONAE_FUNCTIONS_V8_REALM=frozen` selects the frozen realm.

## What else is in the branch

- The branch starts from commit `39de2c73`, between 0.29.1 and 0.30.0. Its Kernel changes are an early copy of [pull request 158](https://github.com/danibram/konae/pull/158), plus what the V8 runner needs in the executor.
- `spikes/functions-performance/load` has the k6 harness, the raw rows and, in `report`, the script that writes the document from them.
- `spikes/functions-engines` has the first probes of V8 and QuickJS-ng.

To work on it again, take the runner, the `v8` kind in `kernel-rs/kernel/src/functions/runtime.rs` and the changes in `kernel-rs/functions-executor`, and move them to the current `main`. Leave the other Kernel changes, which `main` already has in their final form.

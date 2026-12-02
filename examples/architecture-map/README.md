# The architecture map

This static Konae app shows the running architecture. Its `kernel-architecture.svg` comes from [Complete architecture](../../docs/architecture.md#complete-architecture). Regenerate it when that Mermaid diagram changes. Blue boxes mark shared Kernel services.

Publish it from the repository root, with an owner account on the installation:

```sh
KONAE_EMAIL=you@example.com KONAE_PASSWORD=... bun run konae -- login --dir /tmp/konae-map --url http://localhost:4173
bun run konae -- init --dir /tmp/konae-map --name "Konae architecture"
rm -rf /tmp/konae-map/app && cp -R examples/architecture-map /tmp/konae-map/app
bun run konae -- publish --dir /tmp/konae-map
```

`init` writes an app folder, and the second line puts this app's sources in its `app/`. To let anyone open the map without an account, set `visibility` to `"public"` and `signupPolicy` to `{ "mode": "closed" }` in `/tmp/konae-map/konae.json` before the first publish.

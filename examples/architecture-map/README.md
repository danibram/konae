# The architecture map

The [architecture guide](../../docs/architecture.md#complete-architecture) traces a release and a request. This app shows all the modules together. Regenerate `kernel-architecture.svg` when you edit the [full Mermaid source](../../docs/architecture/kernel-architecture.mmd). Blue boxes mark shared Kernel services. After regenerating the SVG, match the image dimensions in `index.html` to its viewBox. Update the `data-point` coordinates in `index.html` to center each button on its group of nodes.

To publish from a checkout, start in the repository root. Use a new folder for the map and replace the example URL with your editor address.

```sh
bun run konae -- init --dir /tmp/konae-map --name "Konae architecture"
mv /tmp/konae-map/app /tmp/konae-map/starter
cp -R examples/architecture-map /tmp/konae-map/app
bun run konae -- login --browser --dir /tmp/konae-map --url http://localhost:4173
```

To let anyone open the map without signing in, set `visibility` to `"public"` and `signupPolicy` to `{ "mode": "closed" }` in `/tmp/konae-map/konae.json` before publishing.

```sh
bun run konae -- publish --dir /tmp/konae-map
```

Open the published address and select **App modules**. The map should move to the Auth and Actions nodes.

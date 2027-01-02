# The Kernel publishes validated artifacts

Status: accepted.

An app can start in a browser and move to another machine. The destination needs the published bytes even if it lacks the original compiler. Running npm scripts inside the Kernel would give dependencies access to every app the process serves.

## Decision

The Kernel checks the artifact trees an app supplies before [activating a release](0005-schema-sql-is-the-only-model-and-a-release-is-all-or-nothing.md).

| Tree | Contract |
| --- | --- |
| `dist/` | The Build Artifact supplies `version`, `entrypoint`, `files` and optional base64 `encodings`. The Kernel requires `index.html`, decodes files and checks paths and sizes. It reserves `/_konae/*` and applies the [hosted code policy](0002-browsers-reach-data-through-named-server-actions-and-owners-through-konae.md). |
| `server/` | Apps with Functions supply a separate private Server Artifact. The Kernel checks `konae-functions/1` and [prepares the bundle on the destination](0017-typescript-functions-and-wasm-runner.md). |

### Static pages

The standard browser, CLI and folder builders share `src/lib/static-artifact.js`. Root HTML files and HTML under `pages/` become pages. The builder strips the `pages/` and `public/` prefixes, includes all public files and follows page and stylesheet references for other assets. A missing reference fails the build with its path. Passing the Validation Gate alone cannot prove that the build will succeed.

When a page needs the SDK, a whole document keeps its head and loads `/runtime.js` through a loader that resolves the app's base path. A fragment uses the app document and supplies its title and icons. Static pages that need no SDK skip injection. After [route and page matching](0016-public-pages-and-search-indexing.md), unknown paths return a 404 in `pages` mode, the default, or `index.html` in `spa` mode.

### Local builds and preview

The editor previews drafts with `esbuild-wasm` in a separate worker. It parses and links dependencies without executing them in the tab that holds provider keys. The tab's memory limits the size of the draft.

`app/package.json` pins direct dependencies to exact versions. The browser requests those versions from esm.sh and pins the other listed packages through `deps`. The service sees those names. Local builders read `node_modules`. The resulting bytes can differ. Published pages need no connection to esm.sh.

When managed builds are off, any builder can supply the artifacts. The Kernel checks both the publisher's authority and the artifacts.

### Managed builds

When the installation enables managed builds, the editor, agent and CLI use `project_build` there. The build identity covers the candidate Capsule, including deletions, binary encodings and lockfiles, plus effective modules and settings.

The installation worker and [packaged CLI](../cli.md#build) isolate package resolution from script execution in two disposable, unprivileged Linux guests with pinned tools.

1. The first guest converts the npm lockfile to a temporary Bun lockfile and runs `bun install --frozen-lockfile --ignore-scripts` against the public npm registry. The supervisor caches the resulting archive under a key that includes the manifests, locks, toolchain and install command. The supervisor destroys that guest.
2. The second guest gets the cache and a private copy of the Capsule. It has no network, Kernel credentials or Kernel sockets. The supervisor limits CPU, memory, disk, processes and time. The guest runs `bun install --offline --frozen-lockfile` and uses `npm run` for root lifecycle hooks. Both guests use hard links within their own filesystems to avoid a second copy of package files. The offline guest runs the standard builder or the `app/build.json` recipe. Version 1 delegates pages to the recipe. Version 2 can delegate both trees with `server: "recipe"`.

The supervisor validates both outputs outside the guest and destroys it. Clients can resume logs by cursor with `project_build_read` and inspect structured diagnostics. Cancellation terminates the process tree and yields no publishable result.

### Review and publication

A successful managed build returns an expiring reference to immutable artifacts. `project_build_review` opens those artifacts. `release_plan` accepts a matching reference from the target installation. Changes to sources, modules, settings or permissions invalidate a stale plan. `release_apply` activates the reviewed bytes without rebuilding them. See [Build and publish](../reference/projects-and-releases.md#build-and-publish).

The release records the source revision, build reference, artifact digests, effective configuration and toolchain and recipe provenance. Each Function version binds its normalized declaration and ESM digest.

## Consequences

Imports and restores validate the artifacts the folder carries. Rebuilding a v2 recipe requires Konae 0.18.0 or later. Recompiling at publication could change the reviewed bytes, and making a specific compiler part of the folder format would tie portable apps to that compiler.

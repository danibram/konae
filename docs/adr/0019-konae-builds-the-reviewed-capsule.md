# Konae builds the reviewed Capsule in a disposable Linux environment

Status: accepted. Updates the managed-build path alongside [ADR-0006](0006-dist-is-the-publishing-contract-and-the-editor-builds-in-the-browser.md).

Browser builds in the editor remain useful for instant local draft previews, but publishing production pages and TypeScript Functions across the editor, agent, and CLI requires one reproducible build environment that produces immutable artifacts reviewed before release.

## Decision

### One managed build pipeline for editor, agent, and CLI

- When an installation enables managed builds, the connected editor, build agent, and `konae publish` all request `project_build` on the target installation (for both static apps and apps with Functions). Local builds (`konae build` / browser preview) remain available for offline development and draft previews.
- `project_build` snapshots the candidate Capsule (including deletions, binary encodings, lockfiles, and effective project modules/settings), computes a build identity digest, and returns an opaque expiring reference to immutable `dist/` and `server/` artifacts plus structured diagnostics (phase, code, message, relative path/position).
- `project_build_read` streams stdout/stderr events by cursor so clients can disconnect and reconnect; `project_build_cancel` terminates the entire process tree and leaves no publishable reference.
- `release_plan` requires a valid reviewed build reference from that installation (reusing an existing build when inputs and context match). Any change to sources, modules, settings, or permissions between plan and apply invalidates the plan. Imported or restored folders retain their published artifacts until the next source publish.

### Two-stage disposable Linux guest

- Both the installation build worker and the packaged CLI run inside a disposable, unprivileged Linux guest with pinned toolchain digests (Node/npm, esbuild, recipe runner).
- **Stage 1 (networked resolve):** runs `npm ci --ignore-scripts --no-audit --no-fund` against the public npm registry to populate a verified dependency cache, then destroys the guest.
- **Stage 2 (offline build):** mounts the verified cache and a private copy of the Capsule with **no network access**, no Kernel credentials/sockets, and resource limits (CPU, memory, disk quota, process tree, timeout), runs `npm ci --offline --foreground-scripts`, and executes the standard builder or declared `app/build.json` recipe (v1 for pages + Konae-bundled Functions; v2 with `server: "recipe"` for both trees).
- The supervisor outside the guest validates all output artifacts against the Kernel's static and `konae-functions/1` contracts before recording success, then destroys the guest.

### Publication provenance and versions

- Each confirmed publication records its source revision, build reference, artifact digests, effective modules/settings, and toolchain/recipe provenance.
- Each Function's version tracks its normalized declaration (route, methods, access, Actions) together with its ESM digest; the published release pins the exact set of Function versions and app artifacts.

## Rejected options

- **Relying on browser esm.sh builds for production publishing.** Produces different dependency resolution than `node_modules` and cannot execute declared build recipes or private Functions builds uniformly across CLI and editor.
- **Running npm lifecycle scripts with network access or inside the Kernel process.** Exposes Kernel credentials, files, and other builds to untrusted package scripts.

## Consequences

- Editor, agent, and CLI publish the exact bytes reviewed on the target installation.
- App folders remain portable: `app/build.json`, lockfiles, and built `dist/` + `server/` travel in exports (rebuilding a v2 recipe folder requires Konae 0.18.0 or later).
- Browser esm.sh builds remain scoped to local draft preview in the editor (ADR-0006).

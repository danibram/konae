# dist/ is the publishing contract, and the editor builds in the browser

Status: accepted.

An app may be built in the editor's tab, by `konae build` on a laptop, or by any builder its owner prefers. The Kernel holds every app's database and accounts in one process, so it must never run an app's code or its packages to build it, and it must not trust what a builder hands it.

When an installation enables managed builds, the connected editor, agent and CLI review an immutable result from its build worker. Publishing activates that result by reference. The browser build below remains the local draft preview. Imports and restores still validate the static and server artifacts in the app folder. [Managed build decision](0022-konae-builds-the-reviewed-capsule.md)

## Decision

### Any builder may write `dist/`, and the Kernel checks it

The client sends a Build Artifact with `version`, `entrypoint`, `files`, and optional `encodings`. The Kernel requires `index.html`, decodes the binary files, and checks paths and sizes before installing the files under `dist/`. The project manifest declares `routing` as `"pages"` or `"spa"`. A release with Functions also carries a separately validated Server Artifact. The Kernel prepares the Functions bundle for its configured runner before serving it. [Server functions](../functions.md#build-and-run)

The Kernel serves the static artifact under the Content Security Policy of ADR-0002 and reserves `/_konae/*`. A builder includes the SDK loader for a whole-document page when the app needs the SDK. Owner authentication identifies who may publish. The artifact still has to pass release validation.

### The static publishing rules

The standard CLI, browser and app folder recipes use `src/lib/static-artifact.js` to decide which files of `app/` become the artifact. The file is plain JavaScript with no imports so all three can load it.

- Every `.html` at the root of `app/` and under `pages/` is a page, served without the `pages/` prefix. Files under `public/` are served as they are, without the prefix. Every other file ships only when a page, or a stylesheet a page loads, references it. A reference to a file `app/` does not hold refuses the build with the path.
- When the app needs the SDK, a whole-document page keeps its head and loads the SDK from `/runtime.js` through a loader that knows the page's base path. A fragment page runs in the app's document, and its `<title>` and icon links move into that document's head. When the app needs no SDK, the builder skips SDK injection.
- `routing` is `"pages"` by default, where an unknown path answers 404 with `404.html`. `"spa"` answers `index.html` for every unknown path.
- `encodings` names the files that travel as base64, so images and fonts publish.
- Each builder uses the same static artifact rules, but the built files are not guaranteed to be byte-identical. The editor resolves packages through esm.sh, while local builders use the package contents installed in `node_modules`.

### The editor builds in the browser

The editor bundles `app/` with `esbuild-wasm` in its own worker (`src/runtime/browser-build.ts`). Bundling parses and links source without running it, so a dependency cannot act during a build, and the worker is apart from the editor's context, which holds the model provider's keys. When actions is on, the Validation Gate checks the schema and `actions.json`, not the build, so a page that names a missing file fails at build or publish, not at `validate_capsule`. With actions off, both files may be absent.

### An app may import npm packages

`app/package.json` lists packages under `dependencies` with exact versions, and that file is the one declaration. The agent and the owner edit it. The editor's build fetches a listed package from esm.sh at that version, with every other listed package pinned through esm.sh's `deps` parameter, and reads only that origin. `konae build` and the folder's build script read the same packages from `node_modules`. The published app loads nothing from esm.sh, and its Content Security Policy does not change.

## Rejected options

- **Build in the Kernel.** Package lifecycle scripts, bundler plugins and module evaluation are code execution inside the process that holds every app's database. Containing them needs a sandbox per build, which is the per-app cost the product exists to avoid.
- **Make a compiler or a project layout the contract.** Either may change without changing what a Deployment needs.
- **Serve unbundled sources.** An app could then use no TypeScript, no imports between files and no packages.
- **Run the builder in the editor's own context.** The editor holds provider keys, and a build is the moment an app's dependencies get near them.
- **A registry of allowed packages with a generated lock.** The build already runs on the owner's machine, so Konae has no reason to choose which libraries an app may use.
- **Carry binary `public/` files through the editor's saved sources.** This decision is superseded by the 2026-11-15 source contract. The editor and Kernel now store the same text and binary files under `app/`, and enforce shared path, count and decoded-size limits.

## Consequences

- Build time and memory are the owner's tab, which bounds how large an app built in the editor can be. A larger app builds on its owner's machine and publishes its `dist/`.
- The editor's build and `konae build` use the same package versions but not byte-identical bundles, because esm.sh compiles a package for `es2022` and npm ships what the author published. esm.sh sees the list of packages an app names.
- A page that names a root-relative URL leaves the app's prefix on a path address. The TypeScript build reports the warning; the Kernel does not run that warning check (ADR-0014).

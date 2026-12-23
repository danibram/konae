# The Capsule

The Capsule is the part of an app you edit: the `app/` folder inside its [app folder](./architecture.md#the-app-folder). The editor, the build agent and the CLI all read and write these same files.

## Layout

```text
app/
├── index.html
├── about.html        # every .html at the root is a page
├── 404.html          # answers an unknown path under the default routing
├── pages/            # more pages, published without the prefix
│   └── auth/         # optional, the app's own sign-in, invitation and password pages
├── public/           # published as they are
├── styles.css
├── app.js            # or src/main.ts, src/main.tsx
├── src/
│   └── feature.ts
├── package.json      # optional, the npm packages the app imports
├── schema.sql
└── actions.json
```

`konae.json` sits beside `app/` in the app folder. It holds the app's ID, name, visibility, Signup Policy, sign-in methods, contact email, module state and manifest. The manifest sets routing and the origins a page may fetch (`connects`).

An app that uses more pieces keeps their declarations in `app/` too.

| File | What it declares | Read |
| --- | --- | --- |
| `functions.json` and source files under `functions/` | Server functions | [Server functions](./functions.md) |
| `crons.json` | The timing and targets of cron jobs | [Run a function on a cron schedule](./functions.md#run-a-function-on-a-cron-schedule) |
| `search.json` | Tables and columns indexed for full-text search | [Search app data](./guides/search-app-data.md) |
| `file-intake.json` | File intake sources and consumers | [File intake](./file-intake.md) |
| `ftp.json` | FTPS destinations | [Receive files over FTPS](./ftps.md) |
| `schema-transforms.json` | Steps that carry existing rows through a rename or backfill | [Carry data through schema changes](./guides/schema-transformations.md) |

The build puts the Function bundles and active cron declarations in the private `server/` directory.

## What each file does

| File | Role |
| --- | --- |
| `app.js`, `src/main.ts` or `src/main.tsx` | The entrypoint, the first of `src/main.tsx`, `src/main.ts` and `app.js` held. The build bundles its relative imports and the npm packages it imports by name. |
| `index.html`, other `.html` | Pages. Every `.html` at the root and under `pages/` is a page. Pages under `pages/` publish without the prefix. A page without a doctype or `<html>` is a fragment, and the build puts the entrypoint into it. A whole document keeps its own body and runs only the scripts it names. |
| `styles.css` | Styles the pages load. |
| `schema.sql` | The only model of the database. It states what the database should be. It may only create tables and indexes, and it must be safe to run twice, because the editor preview runs it again each time it opens. |
| `package.json` | The npm packages the app imports, under `dependencies` with exact versions. A version range is refused. The editor's build reads them from esm.sh, and `konae build` reads them from `node_modules`. The published app holds their code and loads nothing from another origin. |
| `actions.json` | The Server Action declarations. See [Server Actions](./server-actions.md). |
| `404.html` | The page answered for a path the Deployment does not hold, under the default routing mode. |
| `public/` | Files published as they are. |

At publish, at import and when the `kernel` binary starts the folder, the Kernel compares `schema.sql` with the live database and derives the schema change. A new table, column or index applies. A dropped table, a dropped column or a changed column type shows the owner what it deletes and applies only once the owner confirms. [The Gate and the Kernel](./gate-and-kernel.md#schema-changes-at-publish) has the details.

## From Capsule to Build Artifact

A Deployment serves the Build Artifact built from the Capsule, not the Capsule. Every builder makes it by one rule set.

- Each page gets the SDK injected.
- The files the pages load, and `public/`, are included.
- Binary files travel as base64, named in `encodings`.
- A build that names a file the Capsule does not hold is refused.
- A Capsule that holds an entrypoint is refused when every page is a whole document that loads no script, because the entrypoint would never run. The build and the Validation Gate answer with one sentence, such as `index.html is a whole document that loads no script, so app.js never runs and the page stays empty. Drop its doctype and its <html>, <head> and <body> tags so the build puts app.js into it, or add <script type="module" src="app.js"></script> to it.`

The routing mode is `pages` by default. A path the artifact does not hold answers 404 with its `404.html`. In `spa` mode such a path serves `index.html`. The builders and the Kernel refuse any other mode with the same words.

`konae build` and `konae publish` minify the bundle with `NODE_ENV` set to `production`, and `konae dev` builds it readable. In a folder from `konae init` or `konae export`, they run its `npm run build`, after one `npm install` when `node_modules` is missing. That build type-checks `app/src/` against `actions.d.ts` when it holds TypeScript, so a call to an action that does not exist, or with an input it does not take, stops the build before `dist/` changes.

The Gate checks the schema, `actions.json` and that a page runs the entrypoint. A page that names a missing file passes the Gate and fails at build or release. See [Named divergences](./divergences.md).

## What the published page may do

A published app runs under the Kernel's Content Security Policy. Its own inline scripts and same-origin files load. Inline event handler attributes such as `onclick="..."` and other origins do not. Attach listeners in JavaScript and keep scripts and fetches on the app's own origin, except the origins `manifest.connects` lists, which a page may fetch. The editor preview applies no such policy, so code that works there can still fail once published.

## Where the sources live

The editor and the CLI edit the same `app/` files. The editor saves your hand edits as you type. The Validation Gate checks the build agent's proposals and the release declarations, and the Kernel checks them again at publish.

An app made with `konae init` opens in the editor as it is. It needs no `sources.json`, no `manifest.runtime` and no separate mode for folder edits. Once the server holds an app's sources, an older backup in the browser cannot replace them.

Binary files such as images travel in a separate upload, encoded as base64. The project list reads only each project's metadata. Opening a project fetches its files.

## Read next

- [Server Actions](./server-actions.md)
- [The Gate and the Kernel](./gate-and-kernel.md)
- [Edit files with the CLI](./guides/edit-files-with-the-cli.md)
- [Named divergences](./divergences.md)

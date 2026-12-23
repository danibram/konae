# Named divergences

An app runs in three places: the editor preview, `konae dev` and a published Deployment. This page lists where they differ and where to try each one.

These are not bugs to paper over. Say them when they matter.

| Divergence | The editor preview | `konae dev` and a Deployment |
| --- | --- | --- |
| [Content Security Policy](#preview-and-published-app) | Applies none | Refuse inline handlers, other-origin fetches, WebAssembly and `eval` |
| [Routes, timers, email, Usage and calls](#what-the-preview-lacks) | Has none of them | A Deployment runs them. `konae dev` captures email and calls, pauses schedule timers and has test controls |
| [Functions](./functions.md#build-and-run) | Does not run Functions | Both use the configured Functions runner |
| [Page paths and `<head>` tags](#what-the-preview-lacks) | One `srcDoc` document with no app URL | Resolve declared page paths and write the head |
| [Email](#email-on-konae-dev) | Sends none | `konae dev` writes it to a local file. A Deployment sends it |
| [File size](#file-size) | Refuses a file over 2 MiB | Refuse at `KONAE_FILE_MAX_BYTES`, 2 MiB by default |
| [Google sign-in](#google-sign-in) | Refuses it | A Deployment runs it once the owner sets it up. `konae dev` refuses it |
| [npm packages](#npm-packages) | Fetched from esm.sh | Read from `node_modules` |
| [Schema changes](#preview-database-and-schemasql) | Never changes a table it has | The Kernel derives the change at publish |
| [Pages that load no script](#gate-and-publish-builders) | The Gate refuses them when a module with a browser call is on | The builder refuses them under the same condition |

## Preview and published app

The editor preview applies no Content Security Policy. Inline handlers, other-origin fetches and WebAssembly can still run there. A published app and `konae dev` refuse them.

Attach listeners in JavaScript. Keep scripts and fetches on the app's own origin. A fetch may also reach an origin that `manifest.connects` names.

```html
<!-- Runs in the preview, refused once published -->
<button onclick="save()">Save</button>
```

The policy's `script-src` is `'self'` plus the SHA-256 of each inline script. It names neither `'wasm-unsafe-eval'` nor `'unsafe-eval'`. So a published app and `konae dev` refuse WebAssembly, `eval` and `new Function`.

A library that compiles WebAssembly, such as a PDF renderer, works in the preview. Once published, it fails in the browser console with `Compiling or instantiating WebAssembly module violates the following Content Security policy directive`. Pick a library that runs without WebAssembly, or do that work outside the app.

## What the preview lacks

The preview has no HTTP routes, schedule timer, notice email, Usage store or call outbox. Try these on a published Deployment, or use the local test controls. In `konae dev`, `konae test schedule` runs a scheduled mutation or cron job on demand. [CLI test controls](./cli.md#test)

Turn on HTTP routes with `module_set` for `http`, and outgoing calls with `module_set` for `calls`. Both require `actions`. `connects` stays in the Capsule manifest and controls the page's `connect-src`.

The editor preview opens one `srcDoc` document in an iframe. It has no app URL or page history. So it cannot resolve declared page paths or populate `miniapp.page.params`. Use `konae dev` or a Deployment to check page paths. The preview writes no `<head>` tags for row values.

The editor preview writes no canonical addresses, page cards, `robots.txt` or sitemap. `konae dev` writes them, using its local host as the address. Check the `seo` module on `konae dev` or a published Deployment.

The editor preview uses the project's saved `files.fileAccess` option. It does not read a published Deployment's module state. An owner change to `fileAccess` takes effect in the Deployment, and in `konae dev` after it pulls the settings. The preview may not see the change until its project state is refreshed.

Saved public assets work in the preview. That includes images in `public/`, linked stylesheets, imported CSS, media conditions and SVG fragments. Two cases need `konae dev` or a Deployment:

- a programmatic `fetch()` of a local saved asset;
- a URL created at runtime that points to a local saved asset.

The preview's missing Content Security Policy still allows fetches to other origins.

## Email on konae dev

`konae dev` sends no email. Account email and notices land in the folder's `.konae/kernel/mail-testbox.jsonl`, and `konae events` lists them.

Its test mode also:

- captures outbound calls;
- pauses schedule timers;
- refuses Google sign-in;
- blocks browser connections to other origins.

Test mode is not an OS sandbox for npm scripts or other shell commands.

## File size

The editor preview refuses a file over 2 MiB. A Kernel refuses at its own `KONAE_FILE_MAX_BYTES`, 2 MiB unless the operator raised it, and names the number.

`konae dev` applies the same 2 MiB per file, and `KONAE_FILE_MAX_BYTES` raises it there. Its quota for all files is 1 TiB unless `KONAE_FILES_QUOTA_BYTES` names another. That quota lets `dev --reset` import the files of a published app.

## Google sign-in

The editor preview has no Google sign-in, and `miniapp.auth.signInWithGoogle()` refuses there. Try it on a published Deployment once its owner has set the app's Google client and turned Google on. [Accounts and access](./accounts-and-access.md#sign-in-with-google) says how.

## Access screens

The editor preview has one page and no accounts. `signInWithPassword` and `signUp` sign in the test person, `options` always offers email and password, and the passkey and email link calls refuse. Try `pages/auth/` on `konae dev` or a published Deployment.

## npm packages

The editor's build fetches npm packages from esm.sh. `konae build` and an app folder's `npm run build` read them from `node_modules`. Both use the exact versions in `package.json`. The bundles are not byte-identical, because esm.sh transforms packages for its CDN.

## Preview database and schema.sql

The editor preview re-runs `schema.sql` on its own test rows and never changes a table it already has. A Kernel derives the schema change at publish, and asks before one that deletes data.

When the preview schema is behind, the Gate cannot check the preview rows. It shows `PREVIEW_BEHIND`, names the schema difference and says to try the change on `konae dev` or a Deployment. The validation summary says it skipped the preview-row checks.

## Gate and publish builders

When `actions` is on, the Validation Gate checks the schema and `actions.json`. When `files` is on, it checks the file access declarations. Both doors refuse a Capsule that uses a module that is off.

The Gate and the builder refuse a Capsule whose pages are all whole documents that load no script, when a module with a browser call is on. A static Capsule with no browser calls may use whole documents without scripts.

A page that names a missing file fails at build or release, not at `validate_capsule`. Check every path you write.

## Read next

- [The Gate and the Kernel](./gate-and-kernel.md)
- [The Capsule](./capsule.md)
- [CLI](./cli.md)

# Example apps

The repository holds working apps you can copy. Tests run each one against the Kernel, so each also shows a rule the Kernel enforces.

| Set | Where | What it is for | Run it |
| --- | --- | --- | --- |
| [Showcase](#showcase) | `examples/showcase/` | Six complete apps. Copy `starter` first | `bun run examples/showcase/replay-all.ts` |
| [Product fit](#product-fit) | `examples/product-fit/` | Nine small apps, each checking one kind of behavior | `bun run examples/product-fit/smoke.ts` |
| [Probes](#probes) | `examples/probes/` | Eleven small Capsules, each proving one kind of app or one refusal | `bun run examples/probes/replay-all.ts` |
| [The docs site](#the-docs-site) | `examples/site/` | The home, these docs and `llms.txt` | Its `README.md` |
| [The home and the architecture map](#the-home-and-the-architecture-map) | `examples/invitation/`, `examples/architecture-map/` | The invitation form and a map of the system | Each `README.md` |

## Start from an example

Write an app folder with `konae init`, then put the example's sources in its `app/` in place of the template's. The generated `konae.json` stays.

```sh
bun run konae -- init --dir /tmp/my-journal --name "My journal"
rm -rf /tmp/my-journal/app && cp -R examples/product-fit/journal /tmp/my-journal/app
bun run konae -- dev --dir /tmp/my-journal
```

## Showcase

`examples/showcase/` holds six apps. Each has a `replay.ts` that starts its own Kernel, publishes the app, runs every flow and refusal, and removes its data when it exits.

| App | What it is |
| --- | --- |
| `examples/showcase/starter` | The typical app in one, and the one to copy first. It has a public landing and API, verified open signup, and member, team and admin areas |
| `examples/showcase/inbox` | A private operations inbox fed by signed webhooks |
| `examples/showcase/club` | A members-only book club with private and shared files |
| `examples/showcase/gallery` | A public portfolio with a contact form and a JSON feed |
| `examples/showcase/habits` | A personal tracker used from two devices |
| `examples/showcase/booking` | A room board with a public view and staff sign-in |

```sh
bun run examples/showcase/replay-all.ts
```

## Product fit

`examples/product-fit/` holds nine apps. A smoke run publishes eight of them on an isolated Kernel and checks them over HTTP and MCP, then opens each one in Chrome. The smoke run skips `blog`, and the page-path tests cover it.

| App | What it is |
| --- | --- |
| `examples/product-fit/launch` | An anonymous waitlist with a guard on repeat addresses |
| `examples/product-fit/journal` | Two accounts with private rows |
| `examples/product-fit/board` | A private team board with an allowlist and member and admin permissions |
| `examples/product-fit/portfolio` | An authenticated upload and a public gallery |
| `examples/product-fit/poll` | Anonymous votes with totals |
| `examples/product-fit/feed` | Anonymous JSON-RPC reads and writes, and a signed ping |
| `examples/product-fit/blog` | Rows that answer `/posts/:slug`, with each row's title, description and image in the HTML head |
| `examples/product-fit/docs` | A multi-page artifact built from `pages/` and `public/` |
| `examples/product-fit/probe` | A contract probe rather than an end-user app |

```sh
bun run examples/product-fit/smoke.ts
```

## Search and OCR

- [Trail catalog](../examples/trail-catalog/README.md) searches three sample routes with an FTS5 index.
- [Byte counter](../examples/byte-counter/README.md) counts a request body and records deliveries from an FTPS device through a scheduled Function.
- [Fieldnotes](../examples/fts5-notes/README.md) searches the titles and bodies of a public notebook through the `search` module.
- [Knowledge base](../examples/knowledge-base/README.md) uses OCR to read a private upload and saves the text as Markdown.

## Probes

`examples/probes/` holds eleven small Capsules. Each has a replay that proves one kind of app works on the Kernel where no showcase replay does, or pins the refusal both doors give. Among them are `notify` (email when a row changes), `schedule` (work the timer runs) and `calls` (a tasks app that escalates to a desk app). [The probes README](../examples/probes/README.md) says what each one proves.

```sh
bun run examples/probes/replay-all.ts
```

## The docs site

`examples/site/` is the home, these docs, `llms.txt` and the legal pages, in one app. The legal pages are in Spanish, and the home has a Spanish copy at `/es/`. It publishes the markdown under `docs/` as static files at `/docs/`, renders it with an npm package, and searches it with one anonymous Server Action. Its `README.md` has the commands to publish it.

## The home and the architecture map

`examples/invitation/` is the form the home sends a visitor to for an invitation code. It has one table, one anonymous action, a guard and a notice to the owner. `examples/architecture-map/` is a static map of the system. Each has a `README.md` with the commands to publish it.

## Read next

- [Server Actions](./server-actions.md)
- [First app from the editor](./guides/first-app-from-the-editor.md)
- [Pick the smallest piece](./pieces.md)

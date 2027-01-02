# The Konae site

The home, the docs, `llms.txt` and the legal pages of Konae, published as one Konae app. On konae.es it answers as the app's custom domain: the home at `/`, the Spanish home at `/es/`, the docs at `/docs/`, the index for agents at `/llms.txt`, and the privacy policy and terms at `/politica-de-privacidad` and `/terminos-y-condiciones`. The markdown under `docs/` is the only source of the docs.

The home opens with the Refugio landscape. A working list lets visitors add a name and replay how the app was built. The rest of the page covers how an app is made, what every app has, the move of an app to another server, the two ways of working on one app, the example apps, a developer section, the questions people ask before requesting an invitation, and the steps to start. The editor in the hero is a recreation in the editor's own words, not a capture, so it needs updating when the editor's labels change.

## Addresses

| Link | Where it points |
| --- | --- |
| Editor and owner MCP | `app.<host>`, where `<host>` is the address the page answers on |
| Docs, `llms.txt`, privacy policy, terms | `/docs/`, `/llms.txt`, `/politica-de-privacidad`, `/terminos-y-condiciones` on the same host |
| Invitation | `<apps>/p/invitation/` |

`<apps>` is the `data-apps` attribute of `<html>` in `index.html`, the domain where this installation's path addresses answer (`KONAE_DOMAIN`). Without it the page uses its own host, which fits an installation that serves this site through the path name `konae-home` instead of a custom domain. [Invitation](../invitation/README.md) is a separate app, because it holds the requests in its own table.

## Files

| File | Role |
| --- | --- |
| `index.html` | The home. |
| `pages/politica-de-privacidad.html`, `pages/terminos-y-condiciones.html`, `legal.css` | The legal pages, in Spanish, and their rules. Raise `?v=` on `legal.css` when it changes. |
| `pages/es/index.html` | The Spanish home at `/es/`. `bun run home:site` writes it from `index.html` and `i18n.js`. |
| `home.js`, `home.css`, `i18n.js` | The home's script, rules and Spanish text. Raise `?v=` in `index.html` when `home.css` or `home.js` changes, because a proxy may let browsers keep CSS and JavaScript for hours. |
| `webmcp.js` | Browsers with WebMCP can search the docs and get setup links. The demo form adds a name to the current page until reload. |
| `public/politica-de-privacidad.md`, `public/terminos-y-condiciones.md` | Keep the Markdown copies in sync with the Spanish legal pages. |
| `public/sql-demo.generated.mjs` | The row-limit box uses the editor SQL checker, bundled by `bun run ui:render`. Run `bash scripts/render-sql-checks.sh` from the repository root after changing the Rust check. |
| `styles.css` | The design system, written by `bun run ui:render`. The home, legal pages and docs use the same Refugio tokens. The renderer copies the landscape and local fonts from public/refugio. |
| `docs.template` | The shell of every docs page: header, navigation, search box and rendered article. Its `?v=` is a hash `bun run docs:site` derives from the shared files. |
| `render.js`, `slug.js` | Render a page body with the pinned `marked`, and give headings the ids GitHub gives them. The generator and the browser share them. |
| `shell.js`, `site.css` | The docs pages' script and styles: diagrams, table of contents and search. |
| `schema.sql`, `actions.json` | The `sections` table and `docs.search`, an anonymous query with a `LIMIT`. |
| `public/card.png`, `public/docs/card.png` | Card images, editable as the `.svg` beside each. `bash scripts/render-card-images.sh` rebuilds them. |

`bun run docs:site` writes `pages/docs/`, `public/docs/content/`, `public/docs/vendor/`, `public/llms.txt` and `seed.sql` from `docs/` and `docs/site.json`. Git ignores all of them.

## Update the discovery files

Add each skill under `public/discovery/agent-skills/<name>/SKILL.md`. Its YAML header must include a `name` that matches the directory and a `description`. Run `bun run docs:site` to update the SHA-256 digest of each file in `public/discovery/agent-skills/index.json`. Commit the index with the skill.

The generator links the guides, OpenAPI file, catalogs and skill index from `public/llms.txt`. For another domain, update `siteOrigin` in `scripts/docs-site.ts` and the URLs in `public/openapi.json` and `public/discovery/`. Check the links and skill index with `bun test --timeout 30000 scripts/docs-site.test.ts scripts/site-discovery.test.ts`.

## Add or change a docs page

Edit the markdown under `docs/`. Add a page to the navigation in `docs/site.json`. The generator already includes every file under `docs/adr/`, so link a new decision from `docs/adr/README.md`. Write links to other pages as relative `.md` paths, such as `./capsule.md#layout`, so they work in the repository and on the site. Write a diagram as a `mermaid` code block and say the same in the paragraph under it, because an agent reads the markdown and search skips the block. `bun run docs:site` copies `@mermaid-js/tiny` into `public/docs/vendor/`, about 2.9 MB that only a page with a diagram loads. A page that only keeps an old address alive goes under `unlisted` in `docs/site.json`.

Run `bun test --timeout 30000 scripts/docs-site.test.ts` from the repository root. It checks navigation, links, diagram captions, the ADR index and search rows. It also checks the MCP reference against registered tools and the operator table against storage and copy settings in the Kernel.

Search opens the heading that contains the match, including nested headings. The generator skips Mermaid source. If a section exceeds the SQL batch budget, split it with a descriptive subheading. After publishing, reload the search rows with the seed command below.

## Publish it

Run these from the repository root, with an owner account on the installation.

```sh
(cd examples/site && bun install)
bun run home:site
bun run docs:site
bun run konae -- init --dir /tmp/konae-site --name "Konae site"
rsync -a --delete --exclude node_modules --exclude .konae --exclude konae.json examples/site/ /tmp/konae-site/app/
(cd /tmp/konae-site/app && npm ci --ignore-scripts)
bun run konae -- login --browser --dir /tmp/konae-site --url https://app.<domain>
```

Before the first publish, set `visibility` to `"public"` in `/tmp/konae-site/konae.json`. Then publish and load the search rows:

```sh
bun run konae -- publish --dir /tmp/konae-site
bun run docs:site --seed /tmp/konae-site
```

To answer on its own domain, run `bun run konae -- domain --set konae.es --dir /tmp/konae-site`, add the TXT record it names, and run it again. An installation without a domain for the site gives it the path name `konae-home` instead, with `acceptSharedOrigin: true`, so it answers `<domain>/`.

To list the public site in search and serve its discovery files under `/.well-known/`, run this once after publishing.

```sh
bun run docs:site --enable-seo /tmp/konae-site
```

The command reads the SEO settings first. If SEO is off, it requires publish access, keeps the configured image or selects `card.png`, then reads the settings again to confirm the change. Run `bun test tests/kernel-seo.integration.test.ts` to check the published routes on a local Kernel.

## Limits

A page cannot live at `/mcp`, because every Deployment answers that path with its runtime endpoint. The reference is at `/docs/reference`.

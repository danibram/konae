# Public pages and search indexing

Status: accepted.

An app can answer on a generated hostname, a custom domain, and a path address, and its rows (such as blog posts or profiles) can need shareable URLs. Search engines need one canonical address and chat clients build link cards from server-rendered `<head>` tags. Listing in search remains an explicit choice of the owner of a public app.

## Decision

### Search indexing (`seo` module)

- `seo` is a switchable module (ADR-0015). While it is off, and on every private app, every response carries `X-Robots-Tag: noindex`. The Kernel's own sign-in, 404, and maintenance pages always carry `noindex`. Since 2026-12-23 an app can [draw its own access pages](0026-apps-may-draw-their-own-access-screens.md). The Kernel leaves `auth/sign-in.html`, `auth/invitation.html` and `auth/password.html` out of the sitemap, and they follow the `seo` switch like any other page of the app.
- A private app answers `/robots.txt` as `text/plain` without `Disallow` rules so crawlers can read `noindex` rather than indexing bare URLs.
- The `canonical` option selects `"domain"`, `"hostname"`, or `"path"` (default: verified custom domain, else generated hostname). Other addresses keep answering without redirecting (ADR-0014).
- On served HTML pages, the Kernel injects into `<head>` the canonical link, Open Graph (`og:url`, `og:title`, `og:description`, `og:image`, `og:type`), and `twitter:card` tags without overwriting existing tags, escaping every value. Pages without `<title>` (and unknown paths in `spa` routing) carry `noindex` and are omitted from the sitemap without failing publish.
- The Kernel generates `/robots.txt` and `/sitemap.xml` when absent from the artifact, and appends a `Sitemap:` line to an app-provided `robots.txt` when missing. Page validators include the release, module options, and chosen canonical address.

### Row-backed page paths (`page` on anonymous queries)

- An anonymous query may declare `"page": { "path": "/posts/:slug", "file": "post.html", "list": "posts.published" }`. Path segments follow HTTP route rules (ADR-0013); `:param` segments (never the first) must match the query's input bindings. Both the Validation Gate and the Kernel enforce `kernel-rs/kernel/src/page-cases.json`.
- For `GET`, precedence is: HTTP route → artifact file → page path → routing-mode fallback. An Action declares `http` or `page`, not both.
- The Kernel binds parameters, runs the query, and on a match serves `file` with the row's `title` (required), `description`, and `image` written into `<head>`, plus `Cache-Control: no-cache` and a row-derived validator. With no row it serves 404.
- Page scripts read parameters from `miniapp.page.params` and build path-prefix-safe links with `miniapp.page.url(path)`. At build time, relative URLs in the page file are prefixed with `../` segments for the declared path depth (no `<base>` tag, which CSP forbids).
- `list` names a no-input anonymous query whose rows populate `/sitemap.xml` (up to 1000 rows per declaration).
- Page paths belong to the `actions` module (ADR-0015), work with `seo` off (getting `<title>` + `noindex`), count as page views in Usage, and use Deployment statement slots without consuming anonymous per-IP Action rate limits.

## Rejected options

- **Listing public apps by default or failing publish on missing `<title>`.** Sharing a link does not imply opting into search engines.
- **Writing canonical/card tags at build time or redirecting non-canonical hosts.** The builder does not know the destination address, and sessions/API keys belong to a host.
- **Query-string URLs (`/post?slug=x`), filename-encoded params (`posts/[slug].html`), or Kernel-rendered bodies.** Path declarations travel with `actions.json` while the page script renders the body.

## Consequences

- Crawlers can read page titles, descriptions and cards without running JavaScript.
- The editor preview is a single `srcDoc` iframe and writes neither SEO tags nor `miniapp.page.params`; test them on `konae dev` or a Deployment ([divergences](../divergences.md)).

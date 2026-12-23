# A Deployment can answer on a hostname, custom domain or path

Status: accepted.

A generated hostname isolates an app immediately. An owner with DNS control can add a domain. A path gives a short address without DNS, at the cost of sharing an origin.

## Decision

### Installation hosts

`KONAE_DOMAIN` supplies the default host suffix and places the editor, owner login and owner MCP on `app.<domain>`. Explicit origin and scheme settings override the defaults. The Kernel refuses the bare domain for editor or MCP traffic because app scripts run there.

The public app with path name `konae-home` answers the bare domain outside `/p/`. The operator assigns the name with `path_set`. The home requires no special build or restart.

### Address claims

| Address | How the installation assigns it | What happens after a move |
| --- | --- | --- |
| Generated hostname | The first release reserves a unique name under the app suffix. `hostname_set` moves it. Previous names stay reserved and redirect with 308 until deletion. | The destination assigns a name under its own suffix. |
| Custom domain | `domain_set` issues a random token and later checks TXT at `_konae.<hostname>`. Only a verified claim reserves the name. | The hostname travels. The destination issues its own token because anyone can edit an export. |
| Path | `path_set` enables `/p/<id>` and optionally `/p/<name>`. The ID address stays available beside the name. | A new ID replaces the old one. The name survives if available. |

A Deployment may have one verified alias. The Kernel excludes installation hosts and the app suffix. A verified alias lasts until cleared. Checking DNS on every request would let visitors trigger lookups. The proxy terminates TLS and forwards `Host` unchanged. The alias uses HSTS without `includeSubDomains` and becomes the host for email links.

### Shared origins

A generated hostname and an alias have separate host-only sessions. The home and all path addresses share one origin. Scripts there can read one another's DOM and local storage and call another app's runtime. Deployment-specific cookie names prevent accidental collisions but cannot isolate hostile scripts.

For private apps or apps with accounts, the owner must acknowledge that risk with `acceptSharedOrigin: true`. The editor explains it before enabling the path. A public app with `auth` off and anonymous actions needs no acknowledgement.

Since 2026-12-23 the same acknowledgement covers later changes, because an owner can now change access without a release. On an app whose path has no acknowledgement, the Kernel refuses to turn accounts on, make the app private or open signup.

The router strips the prefix before dispatch. The SDK derives it from `location.pathname`. A root-relative URL can escape the prefix, so the builder warns. Rewriting HTML cannot fix URLs constructed in JavaScript, and the page policy forbids `<base>`.

## Consequences

All three addresses can stay active. Users sign in separately on each host. Google sign-in needs registered callbacks for the eligible addresses. See [address rules](../reference/addresses.md) for claims and [public pages](0016-public-pages-and-search-indexing.md) for canonical URLs.

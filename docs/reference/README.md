# Reference

These pages state each MCP tool's arguments, answers and refusals, one topic to a page. They are for anyone who calls Konae's MCP directly.

[MCP tools and guide topics](../mcp-tools.md) lists the tools, the permission each needs and the read-back after each write. [The walkthrough](../mcp-walkthrough.md) runs them in order on one app, with recorded answers.

| Page | What it states |
| --- | --- |
| [Projects and releases](./projects-and-releases.md) | Create a project, plan and apply a release, read the Action Contract, set the contact email, put an app in maintenance and move bytes in transfers. |
| [Accounts and sign-in](./accounts.md) | Signup Policy, sign-in methods, invitations, verified accounts, owner signup, account email and roles inside an app. |
| [Runtime endpoint and action rules](./actions.md) | The runtime endpoint an app's pages call, the statement rules and the shape of an action. |
| [Routes and calls](./routes-and-calls.md) | HTTP routes with signatures, webhooks and API keys, and calls between apps. |
| [Usage, Signals, schedules and notices](./usage-and-signals.md) | Usage, Signals, guards, scheduled work and notices. |
| [Addresses](./addresses.md) | A custom domain, the generated hostname and a path address. |
| [Export and import](./export-and-import.md) | Export an app folder and import it into a new or an existing app. |

## Two endpoints

Konae has two MCP endpoints. Both speak MCP over Streamable HTTP, revision `2025-11-25`.

| Endpoint | Who calls it | With what |
| --- | --- | --- |
| `/mcp` on the editor origin, the owner's MCP | The editor, the build agent and an outside agent, to operate apps | An owner's credential |
| `/_konae/mcp` on the app's host, the runtime endpoint | An app's own pages | An app session |

A tool of the runtime endpoint called on `/mcp` answers that it runs on `/_konae/mcp` with an app session.

## Credentials

To get an owner credential on a local installation:

1. Run `bun run dev:local`.
2. Open `http://localhost:4173/_konae/owner/login` and sign in on the owner sign-in page.
3. Configure `<editor origin>/mcp` in the MCP client, with OAuth or with `Authorization: Bearer <token>`.
4. Call `session_inspect`, whose `can` map says what this credential may do, and `platform_guide` with topic `rules`.

The editor opens `/_konae/owner/login` directly. `/platform-access` serves Clerk sign-in only. The first owner of an installation follows "Create an owner account" and gives the "Installation setup key", which a local install fills in. Every later owner needs an invitation code from the operator, as [Operate an installation](../operate.md#owner-admission) describes.

| Credential | Permissions it can hold | Lifetime |
| --- | --- | --- |
| A token from the owner sign-in page | `read` alone, or `read`, `write` and `publish` | 1, 7 or 30 days |
| `token_create`, from the owner's browser session | Any of `read`, `write`, `publish`, `manage_users` and `export_data` | Up to 30 days, one hour on an installation that signs owners in through Clerk |
| `konae login`, with a password or with `--browser` | `read`, `write` and `publish`, plus `--manage-users` and `--export-data` | 24 hours |
| An OAuth client that redirects to `http://127.0.0.1`, `localhost` or `[::1]` | `read`, `write`, `publish`, `manage_users` and `export_data` | 24 hours, with no refresh token |
| Any other OAuth client | `read`, `write`, `publish` and `manage_users`. Asking for `export_data` answers `Invalid scope.` | One hour, with no refresh token |

Under Clerk every token lasts one hour, whatever its row says.

### Keep secrets out of the agent's transcript

When the agent has no password, `bun run konae -- login --browser` prints an address for the owner to open on the same machine. It saves the token without the token passing through the agent ([CLI](../cli.md#login)).

Set a secret with `bun run konae -- secret set <name>`, which reads the value from stdin. Do not call `secret_set` with the value in the agent's transcript ([CLI](../cli.md#secret)).

### What a credential cannot do

The owner's browser session holds every permission. A delegated token cannot create tokens or add a permission to itself, so ask `login` for every permission the work needs.

The setup key never authenticates a tool. Konae refuses to start on a reachable address while the key is the development default ([Before a Kernel is reachable](../operate.md#before-a-kernel-is-reachable)).

### Refusals

| Request | Answer |
| --- | --- |
| A missing or unknown token | The plain 401 |
| An expired token | 401 with the time it expired and the way back |
| A tool the credential does not list | `Unknown tool or insufficient permission.` with a remedy when available |
| A project outside a token limited to some projects | `Project is outside this token's grants.` Such a token cannot create projects either |

A missing permission names its fix, such as:

```text
app_invitations_create needs a credential with manage_users. Run konae login --browser --manage-users --url <installation URL> --dir <folder>, or use a token from token_create that includes it.
```

## Read next

- [Edit the app's files with the CLI](../guides/edit-files-with-the-cli.md)
- [Add a second owner](../guides/add-a-second-owner.md)
- [MCP tools and guide topics](../mcp-tools.md)
- [Operate an installation](../operate.md)

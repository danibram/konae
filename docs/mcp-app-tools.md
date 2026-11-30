# App MCP tools

App MCP lets an app user's own agent read that user's rows. The app exposes chosen authenticated queries as read-only MCP tools.

Pick App MCP when an app user's assistant should answer from their rows, such as "what are my open tasks?". The owner's MCP on `/mcp` is a different door. It manages the app and is never for the app's users. [Send things out of the app](./what-konae-offers.md#send-things-out-of-the-app) compares App MCP with the other pieces.

The MCP endpoint reads the active release's `actions.json`. A draft does not change the published catalog.

## Declare a tool

Add an `mcp` object with a short description to an authenticated query Action. The Action's input bindings define the tool's MCP input schema.

```json
{
  "version": 1,
  "actions": {
    "notes.mine": {
      "kind": "query",
      "access": "authenticated",
      "statement": "SELECT id, body FROM notes WHERE user_id = ?1 LIMIT 20",
      "bindings": [{ "source": "actor", "field": "id" }],
      "mcp": { "description": "List the signed-in member's notes." }
    }
  }
}
```

The tool uses the same Action, actor binding and row rules as `miniapp.actions.call`.

Then turn the module on and publish:

1. Follow [Turn on an app module](./guides/manage-modules.md#turn-on-an-app-module). Turn on `actions` and `auth`, then `mcp`.
2. Publish the declaration.

The Deployment keeps one MCP endpoint at `/_konae/mcp`.

| Address | Endpoint |
| --- | --- |
| Generated hostname or custom domain | `https://<app-host>/_konae/mcp` |
| Path address | The app base path first, such as `/p/<app-id>/_konae/mcp` |

### What the doors refuse

The Validation Gate and the Kernel accept an `mcp` declaration only on an authenticated query. A mutation, an anonymous Action or another Action kind fails validation. The runtime hides the tool when the `mcp` module or the `actions` module is off.

## Connect an external client

The endpoint is `https://<app-host>/_konae/mcp`. A path deployment includes its mount, for example `https://apps.example.com/p/<app-id>/_konae/mcp`. The same endpoint works through a generated app host or a verified custom domain. Use the app's canonical address for discovery and OAuth throughout one connection.

1. **The operator registers the client.** Public OAuth clients live in `<KONAE_DATA_DIR>/mcp-app-clients.json`. Each entry names the app ID, from `project_inspect` or `konae.json`, and lists exact callback URLs.

    ```json
    {
      "version": 1,
      "clients": [
        {
          "clientId": "desktop-notes",
          "appId": "app_notes",
          "name": "Notes desktop client",
          "redirectUris": ["http://127.0.0.1:8765/callback"]
        }
      ]
    }
    ```

2. **The client discovers the app.** It reads the protected resource at `/.well-known/oauth-protected-resource/_konae/mcp` on the app's address. A path-mounted app includes its base path.
3. **The client asks for the tools.** It opens the advertised authorization endpoint with:
    - `response_type=code`;
    - its registered `client_id` and `redirect_uri`;
    - a random `state`;
    - a PKCE S256 challenge;
    - the exact `resource` URL;
    - the names of the requested tools, as space-separated scopes.
4. **The app user signs in and consents.** The app asks the user to sign in with their app account. A consent page names each requested tool.
5. **The client exchanges the code.** It sends the code with its verifier, the same redirect URI and the same resource.
6. **The client calls the tools.** It sends the returned bearer token to the MCP endpoint. Each tool call runs its published authenticated query as that app user.

## Check it worked

With an app user's bearer token, call `tools/list` and check that the client sees the tools that user granted. Call one tool and check that the rows match that user's access.

Use the app's `/_konae/mcp` endpoint for this check. The owner's `/mcp` endpoint manages the app.

## Details

**Client registration.** The Kernel reads `mcp-app-clients.json` on each OAuth request, so an edit applies without a restart. Konae accepts HTTPS callbacks, and loopback HTTP callbacks for local clients. This v1 flow uses no dynamic client registration and no client secret.

**Codes and tokens.** The code lasts ten minutes and works once. An access token lasts one hour.

**What the Kernel checks.** On each request the Kernel checks the app, the canonical resource, the current release catalog, the client registration, token revocation and the active app account. An OAuth client sees only the app tools it was granted. The Owner OAuth flow and browser SDK credentials grant no app-user MCP access.

**Ending access.** Any of these stops a client's access:

- removing the client registration;
- turning off the `mcp` module;
- suspending the app user;
- revoking the token.

A client can revoke a token at the discovered revocation endpoint with its `client_id`.

**Moving the app.** The operator file and the token store belong to the installation, not the app folder. Export and import keep the app's MCP Action declarations. On the destination installation, register the app ID again and have each user grant access again.

## Read next

- [What Konae offers](./what-konae-offers.md#send-things-out-of-the-app)
- [Manage app modules](./guides/manage-modules.md)
- [Server Actions](./server-actions.md)
- [MCP tools and guide topics](./mcp-tools.md)

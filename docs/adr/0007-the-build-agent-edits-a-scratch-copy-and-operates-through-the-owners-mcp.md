# The build agent proposes edits and the owner approves changes

Status: accepted. Shared conversation recovery remains in staging.

The agent reads files, tool output and rows that can contain instructions. That text cannot grant permission to modify a project. The editor limits the agent's authority before it dispatches a tool.

## Decision

### Candidate files

The editor loads `pi-agent-core` and `pi-ai` on demand. The browser runs the model loop, streams edits and handles interruption. Provider keys stay in the browser. The installation does not proxy model calls. The initial message includes the app. A stable prompt and read-only SDK references keep repeated context small.

`src/agent/capsule-env.ts` gives the agent `read`, `edit`, `edit_json` and `write` over an in-memory copy. A shell would grant access beyond the app. The agent can test a proposal with `preview_test` and inspect startup errors with `preview_errors`. Tests run against a disposable candidate with a named revision and actor. Writes never become preview data.

The [Validation Gate](0004-the-gate-and-the-kernel-refuse-with-the-same-code-and-words.md) reports which checks ran or were skipped. Apply waits for a successful build and a ready preview host. It accepts candidate files, rows and actor into the editable project and preview. Discard drops the candidate. Hand edits and accepted proposals use normal autosave through `project_sources_save`. Autosave runs no second Gate. A later source save invalidates an outstanding release plan.

### Owner tools

Before each turn the editor reads `tools/list` through the [owner's MCP session](0002-browsers-reach-data-through-named-server-actions-and-owners-through-konae.md). Reusing the server's tools keeps their checks and refusals consistent across clients.

- `platformToolPolicy` limits available tools. The editor removes `projectId` from model schemas, rejects calls that supply it and inserts the open project's ID.
- Reads can run immediately, including inspection and a single `SELECT` through `database_execute`. Changes wait for confirmation. The editor checks the project again after approval.
- Credentials, secrets, API keys, exports and transfers stay outside the allowlist. Text in chat reaches the provider. Direct source tools could bypass proposal review.
- `publish` opens the Deploy dialog for the owner to confirm access and publication under the [build contract](0006-dist-is-the-publishing-contract-and-the-editor-builds-in-the-browser.md). Since 2026-12-23, making a published app private or public is a separate `module_set` call that waits for its own confirmation, because [visibility is a live setting](0002-browsers-reach-data-through-named-server-actions-and-owners-through-konae.md#runtime-access). The agent reads changes back through the same interface before reporting success.

## Consequences

An expired session stops owner operations with 401. File editing can continue. A prompt alone could never enforce project scope against instructions embedded in app data.

### Staged conversation recovery

The [acceptance matrix](../implementation/issue-32-mvp-acceptance.md) covers the Pi Durable 1.5.2 path under `VITE_KONAE_DURABLE_STAGING=true` and `?agent=durable-recovery`. One browser generation per Project can write ordered records, effect receipts and immutable file references. Checkpoints bind candidate files and model context to a source revision. Owner history stays outside app exports.

Reading history needs no provider key or task dispatch. Continue reacquires authority and checks current sources. Recovery requires fresh validation, build and preview before Apply. Deploy still requires confirmation. An uncertain write requires explicit reconciliation against the documented read-back. Deleting a conversation cannot clear it. Project deletion refuses active writes and clears project history and authority on success. Returning to the default agent starts from saved sources and leaves staged history available.

# The app declares which modules it uses

Status: accepted.

A static page can run without accounts, SQL or a browser SDK. A capability that an owner turns off must stay off when somebody edits the source or moves the folder. Inferring permissions on every build would let a source edit silently enable that capability.

## Decision

### Contract and state

`src/sdk/contract.ts` defines module permissions, options, dependencies and usage markers. `bun run sdk:render` generates the agent references, platform guide, SDK documentation and Kernel catalog. The Kernel implements the behavior so an exported folder works without Konae. A module such as `http` can expose declarations without adding a browser API.

`konae.json` stores the state and options of switchable modules. Secrets stay outside it. For compatibility, `signupPolicy` and `signInMethods` remain top-level fields even though tools expose them under `auth`. The [account rules](0003-an-account-proves-its-email-before-it-holds-a-session.md) and [file access policy](0009-file-bytes-go-through-one-store-and-the-index-stays-with-the-app.md) apply as soon as the owner changes them.

Since 2026-12-23 `auth` also takes a `visibility` option. The Kernel applies it to the live app and keeps it out of the saved module state, because the release settings already record it. `modules_read` answers the live value in `auth.current.visibility`. [ADR-0002](0002-browsers-reach-data-through-named-server-actions-and-owners-through-konae.md#runtime-access) explains why a release can close an app and never opens one.

### First release and older folders

A switch defaults to off. Templates enable the modules they use. On first release the Kernel can infer missing settings for Files, Auth, HTTP and Calls. Private apps and apps using Files need Auth. Later publishes use installation state. `konae pull` brings it back to the folder.

When a folder predates a switch, the Kernel infers missing state once on open or import, saves it and logs the choice. File entries, legacy policy and SDK references can establish Files use. Visibility, existing accounts or invitations, file access and auth references can establish Auth use. Unreadable legacy evidence favors keeping the capability available. An explicit setting wins. The `kernel` version cannot date a setting because publication rewrites it.

### Changes and refusals

The editor and agents call `modules_read` for state, use and options. `module_set` requires the module's permission and checks any supplied `expected` state. Read back through `modules_read`. The standalone `kernel module` command uses the same operation. A separate tool for each option would duplicate permission checks and editor forms.

| Refusal | Condition |
| --- | --- |
| `module.changed` | The supplied state has gone stale. |
| `module.off` | The Capsule uses a disabled module. The Gate checks known state and the Kernel checks the target installation. |
| `module.in-use` | The owner tries to disable a module the published release still uses. Saving a draft does not change this check. |
| `module.requires` | A required module is off. Enabling another module cannot silently grant its dependencies. |

## Consequences

HTTP, Calls and page queries depend on Actions. OCR needs Files, which needs Auth. API keys require the modules of their scopes. Listing and revoking keys remain possible with HTTP off. A static app can omit `schema.sql` and `actions.json` when Actions is off. Storage protection can still initialize its database. See [Manage modules](../guides/manage-modules.md).

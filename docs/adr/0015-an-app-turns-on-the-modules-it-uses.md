# An app turns on the modules it uses

Status: accepted.

Before module switches, a static app carried declarations and loaded the SDK even when its pages used none of the calls. Each new option also needed its own tool, permission, and editor form. Search listing needed the same way to manage a capability as the existing modules. [Current module controls](../guides/manage-modules.md)

## Decision

### A module is one capability of an app

- A module can expose browser calls, Capsule declarations, and owner options. The Kernel implements its operations. Modules such as `calls` and `http` need no browser call.
- `src/sdk/contract.ts` describes module permissions and options for its generated readers. The Kernel also registers the module's runtime behavior and data contracts.
- `bun run sdk:render` writes the readers: the build agent's prompt, the `sdk` topic of `platform_guide`, `docs/sdk.md` and `kernel-rs/kernel/src/modules.json`. The Kernel reads the last one, so the `kernel` binary checks an option the way Konae does. `src/sdk/contract.test.ts` fails when a reader disagrees.

### `konae.json` says which modules are on

- `konae.json` holds state only for modules whose switch is available: `"modules": { "<name>": { "on": true, "<option>": <value> } }`. An export carries it. A secret never goes there.
- A switchable module defaults to off. On a first release, the Kernel can infer the state of files, auth, HTTP and Calls when the app has no explicit setting for that module. `konae init` and the editor's templates turn on what the template uses.
- `modules_read` and `module_set` expose auth options beside the module switch. In `konae.json`, Signup Policy and sign-in methods stay in the existing top-level `signupPolicy` and `signInMethods` fields, and the `auth` entry stores only `on`. A public app defaults to Open and a private app to Closed. A private first release turns auth on, as does a first release that turns on files. Later changes apply at once and have no draft. This keeps an export readable by the release that predates module settings.
- A module that `konae.json` does not name has no explicit setting for that app.

### The published app never uses a module that is off

- A release is refused when the Capsule uses a module that is off. The Gate uses the project state when it is available. If a dependency state is unknown, publication checks it against the installation. The Gate and Kernel read module dependencies from the generated `modules.json` catalog. Both answer `module.off` with the same sentence, which names the module and says where to turn it on.
- Turning a module off is refused with `module.in-use` while the published app uses it.
- Turning a module on is refused with `module.requires` while a module it requires is off. `http`, `calls` and a page route (ADR-0016) require `actions`. OCR requires Files, which requires Auth. This applies when a Function scans an Intake version without a user session. A private app requires `auth`.
- `http` is in use when the installed release declares an HTTP route. `calls` is in use when the installed release declares a call action. A source save after release does not change either decision.
- An API key needs the modules of its scopes. A key with action scopes needs `actions` and `http`. A key scoped only to files needs `files`. Listing and revoking keys remain available while `http` is off.

### Two tools change every module

- `modules_read { projectId }` needs `read`. It answers every module with its state, its options, what in the app uses it, and what it does right now.
- `module_set { projectId, module, on?, options?, expected? }` needs the permission the contract names for that module. `expected` is the state the caller read, and a call whose `expected` no longer matches is refused with `module.changed`. The read-back is `modules_read`.
- The editor's modules tab is drawn from the contract and calls the same two tools. The build agent gets them through the allowlist of ADR-0007, and a change waits for the owner in a dialog. The `kernel` binary has `kernel module`, which calls the same function.
- `konae dev` reads the folder's `konae.json`. A publish sends `modules` only with the first release. After that the installation's state decides, and `konae pull` brings it into the folder.

### An app made before a module keeps working

- When a Kernel opens an app whose `konae.json` does not name a module, it decides once. It turns the module on when the app uses it, off when it does not, and on when the folder cannot tell. It writes the answer and logs it. An import does the same.
- For `files`, the Kernel decides on when `data/files/index.json` lists a file, the old `manifest.fileAccess` option is set, or a built file names `miniapp.files`. An unreadable file index or artifact means on. An empty or missing index plus a readable artifact with no `miniapp.files` means off.
- For `auth`, the Kernel decides on when the old folder is private, its identity database has accounts or invitations, its old file policy admits all app users, its app uses files, or its sources or artifact use auth. Otherwise a readable public static app with no accounts decides off. An unreadable folder or database means on.
- On a first release with no saved module state, the Kernel makes the same decision from the sources and artifact. It turns `files` on when the sources use `miniapp.files` or name a `/_konae/files/` URL.
- The operator reads what each app got with `kernel modules`, before and after the upgrade.
- The `kernel` field of `konae.json` cannot answer this. Every release rewrites it with the running version.

### The files module owns file access

- `fileAccess` is an option of `files`, not the Capsule manifest. Setting it takes effect at once, including on files already uploaded. It shares ordinary uploads with signed-in users. A destination read query and the uploader-only rule for member FTPS uploads take precedence. [File ownership](./0009-file-bytes-go-through-one-store-and-the-index-stays-with-the-app.md)
- `files` requires `auth` because an upload needs a signed-in app user. A later decision may allow uploads without an account, with its own rules for ownership and access.
- `connects` stays in the Capsule manifest. It adds origins to the page's `connect-src` and does not govern what a call action can reach.

### Module switches

- The switchable modules use `module_set` to change their options and switch.

## Rejected options

- **Plugins the Kernel loads, or a layer in Konae that switches behaviour.** The `kernel` binary serves an exported folder with no Konae around it, so the behaviour has to be Kernel code.
- **One tool for each option.** It is what exists. Each option costs a tool, an allowlist entry and a form, and two options can disagree about who may change them.
- **Options in the Capsule manifest, applied at a release.** The build agent may not save the manifest (ADR-0007), and an agent with MCP alone cannot publish, so it could not operate a module.
- **Leave the database, accounts and files always on.** A static app keeps a database it never opens, and nobody can read from the folder what an app is able to do.
- **Read which modules are on from the Capsule at each release, and store nothing.** The owner could not refuse a capability, options would have no place, and `files` and `seo` add no key to read.
- **Turn on a required module without asking.** An app would gain accounts because someone turned on files.
- **Decide from the `kernel` field whether an app predates a module.** The next publish overwrites the field, and the app would lose its modules.

## Consequences

- A static app can omit `actions.json` and `schema.sql`. The builder omits the SDK when the app needs no browser calls. Installation recovery can still initialize the app database.
- A publish can now be refused for a module that is off. The refusal names the module and the tool, so one call clears it.
- The Validation Gate needs the project's module state. The editor reads it with `modules_read`, and the CLI reads the folder's `konae.json`.
- A tool that a moved module replaces stops existing. An agent that still calls it gets the name of `module_set` from `platform_guide`.
- Words change with the decision. `CONTEXT.md` gets a module entry, and the SDK module entry becomes the part of a module a page calls.
